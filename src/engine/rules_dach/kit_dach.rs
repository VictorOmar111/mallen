use crate::engine::osint_scanner::OsintResult;
use crate::engine::rules_dach::pdf_dach::{generate_dach_micro_pdf, DachPdfFinding};
use crate::engine::rules_dach::registry_dach::DachCompanyInfo;
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use zip::write::FileOptions;
use zip::ZipWriter;

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    format!("{:x}", h.finalize())
}

fn compute_merkle_root(hashes: &[String]) -> String {
    if hashes.is_empty() {
        return sha256_hex(b"EMPTY_DACH_KIT");
    }
    let mut layer: Vec<String> = hashes.to_vec();
    while layer.len() > 1 {
        let mut next = Vec::new();
        for chunk in layer.chunks(2) {
            let combined = if chunk.len() == 2 {
                format!("{}{}", chunk[0], chunk[1])
            } else {
                format!("{}{}", chunk[0], chunk[0])
            };
            next.push(sha256_hex(combined.as_bytes()));
        }
        layer = next;
    }
    layer[0].clone()
}

fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn osint_summary_box(osint: &OsintResult) -> String {
    let dom = esc_html(osint.domain_found.as_deref().unwrap_or("Nicht angegeben"));
    let ssl = if osint.has_ssl { "Aktiv (TLS)" } else { "Fehlend / Ungültig" };
    let fonts = if osint.has_external_google_fonts { "Extern erkannt (Handlungsbedarf)" } else { "Lokal / Nicht erkannt" };
    let us_scripts = if osint.has_us_third_party { "Erkannt (Consent/DPF prüfen)" } else { "Nicht erkannt" };
    let sec_hdr = if osint.has_hsts && osint.has_csp { "HSTS & CSP aktiv" } else { "Unvollständig (HSTS/CSP nachrüsten)" };
    let ecom = if osint.is_ecommerce { "Ja (E-Commerce-Pflichten aktiv)" } else { "Nein (B2B / Informationsseite)" };

    format!(
        r#"<div class="osint-box">
  <strong>Technische OSINT-Basisdaten zum Prüfzeitpunkt:</strong>
  <ul>
    <li><strong>Geprüfte Domain:</strong> {dom} (HTTP {status})</li>
    <li><strong>Transportverschlüsselung:</strong> {ssl} | <strong>Security-Header:</strong> {sec_hdr}</li>
    <li><strong>Externe Google Fonts:</strong> {fonts} | <strong>US-Drittanbieter:</strong> {us_scripts}</li>
    <li><strong>E-Commerce-Erkennung:</strong> {ecom}</li>
  </ul>
</div>"#,
        status = osint.http_status
    )
}

fn render_legal_doc(
    title: &str,
    law_ref: &str,
    tax_id: &str,
    jurisdiction: &str,
    body_html: &str,
) -> Vec<u8> {
    let now = Utc::now().format("%Y-%m-%d %H:%M UTC");
    let safe_title = esc_html(title);
    let safe_law = esc_html(law_ref);
    let safe_tax = esc_html(tax_id);
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="de">
<head>
<meta charset="UTF-8">
<title>{safe_title} — {safe_tax}</title>
<style>
  body {{ font-family: Arial, Helvetica, sans-serif; color: #0f172a; line-height: 1.55; max-width: 860px; margin: 28px auto; padding: 0 22px; font-size: 13.5px; }}
  .hdr {{ border-bottom: 2px solid #0f172a; padding-bottom: 12px; margin-bottom: 18px; }}
  .tag {{ font-size: 10.5px; color: #0369a1; font-weight: bold; letter-spacing: 0.06em; text-transform: uppercase; }}
  h1 {{ font-size: 20px; margin: 6px 0 4px 0; color: #0f172a; }}
  .meta {{ font-size: 12px; color: #475569; }}
  h2 {{ font-size: 14.5px; margin-top: 22px; margin-bottom: 8px; color: #1e293b; border-left: 3px solid #0284c7; padding-left: 8px; }}
  h3 {{ font-size: 13px; margin-top: 14px; margin-bottom: 6px; color: #334155; }}
  p {{ margin: 8px 0; }}
  ul, ol {{ margin: 8px 0 12px 20px; }}
  li {{ margin-bottom: 4px; }}
  .box {{ background: #f8fafc; border: 1px solid #cbd5e1; padding: 12px 14px; border-radius: 4px; margin: 14px 0; }}
  .osint-box {{ background: #f0f9ff; border: 1px solid #bae6fd; padding: 10px 14px; border-radius: 4px; margin: 14px 0; font-size: 12.5px; }}
  .warn {{ background: #fffbeb; border: 1px solid #fde68a; padding: 10px 14px; border-radius: 4px; margin: 12px 0; font-size: 12.5px; }}
  .fill {{ background: #fef08a; padding: 1px 4px; border-radius: 2px; font-family: monospace; font-size: 12px; color: #713f12; }}
  table {{ width: 100%; border-collapse: collapse; margin: 12px 0 18px 0; font-size: 12px; }}
  th, td {{ border: 1px solid #cbd5e1; padding: 7px 8px; text-align: left; vertical-align: top; }}
  th {{ background: #e2e8f0; font-weight: bold; color: #0f172a; }}
  .sig {{ margin-top: 34px; border-top: 1px solid #94a3b8; padding-top: 14px; font-size: 12px; color: #334155; page-break-inside: avoid; }}
  .sig-grid {{ display: flex; justify-content: space-between; gap: 20px; margin-top: 24px; }}
  .sig-col {{ flex: 1; border-top: 1px solid #475569; padding-top: 6px; }}
  @media print {{ body {{ margin: 0; padding: 12px; }} .fill {{ background: #f1f5f9; border: 1px dashed #64748b; }} }}
</style>
</head>
<body>
  <div class="hdr">
    <div class="tag">Firma Pericial Mallen • Compliance-Instrument ({jurisdiction})</div>
    <h1>{safe_title}</h1>
    <div class="meta">Rechtsgrundlage: <strong>{safe_law}</strong> | Referenz / UID: <strong>{safe_tax}</strong> | Stand: {now}</div>
  </div>
  {body_html}
  <div class="sig">
    <strong>Dokumentenfreigabe &amp; Verantwortung (Compliance-Nachweis):</strong>
    <p>Die gelb markierten Platzhalter (<span class="fill">[...]</span>) sind vor Veröffentlichung bzw. interner Inkraftsetzung mit den verbindlichen Unternehmensdaten zu vervollständigen.</p>
    <div class="sig-grid">
      <div class="sig-col">Ort, Datum</div>
      <div class="sig-col">Geschäftsführung / Verwaltungsrat (Name &amp; Unterschrift)</div>
      <div class="sig-col">Compliance-Verantwortliche(r) / DSB</div>
    </div>
  </div>
</body>
</html>
"#
    );
    html.into_bytes()
}

fn build_country_docs(
    jurisdiction: &str,
    tax_id: &str,
    employees: u32,
    osint: &OsintResult,
) -> Vec<(String, Vec<u8>)> {
    // Guardamos (slug_sin_numero, bytes) y numeramos dinámicamente al final (01_, 02_, ...)
    let mut raw_docs: Vec<(String, Vec<u8>)> = Vec::new();
    let domain = esc_html(osint.domain_found.as_deref().unwrap_or("[IHRE-DOMAIN]"));
    let safe_tax = esc_html(tax_id);
    let osint_box = osint_summary_box(osint);

    match jurisdiction {
        "AT" => {
            raw_docs.push((
                "Impressum_Offenlegung_ECG_MedienG.html".to_string(),
                render_legal_doc(
                    "Impressum & Offenlegung (Österreich)",
                    "§ 5 ECG, § 25 MedienG, § 14 UGB & § 63 GewO",
                    tax_id,
                    "AT",
                    &format!(
                        r#"{osint_box}
<h2>1. Verbindliche Anbieterkennzeichnung (Copy-Paste für {domain})</h2>
<div class="box">
  <p><strong><span class="fill">[Firmenwortlaut inkl. Rechtsform, z. B. Muster GmbH]</span></strong><br>
  <span class="fill">[Straße, Hausnummer]</span><br>
  <span class="fill">[PLZ, Ort]</span>, Österreich</p>
  <p><strong>Kontakt:</strong><br>
  Telefon: <span class="fill">[+43 ...]</span><br>
  E-Mail: <span class="fill">[office@ihre-domain.at]</span><br>
  Website: {domain}</p>
  <p><strong>Register- &amp; Steuerdaten:</strong><br>
  UID-Nummer: <strong>{safe_tax}</strong><br>
  Firmenbuchnummer: <span class="fill">[FN 123456a]</span><br>
  Firmenbuchgericht: <span class="fill">[Handelsgericht Wien / Landesgericht ...]</span><br>
  Unternehmensgegenstand: <span class="fill">[z. B. IT-Dienstleistungen / Handel]</span></p>
  <p><strong>Kammer- &amp; Berufsrecht:</strong><br>
  Mitglied der Wirtschaftskammer: <span class="fill">[WKO Wien / Fachgruppe ...]</span><br>
  Aufsichtsbehörde / Gewerbebehörde: <span class="fill">[Magistrat / Bezirkshauptmannschaft ...]</span><br>
  Anwendbare Rechtsvorschriften: Gewerbeordnung (GewO), abrufbar unter <a href="https://www.ris.bka.gv.at">www.ris.bka.gv.at</a></p>
</div>
<h2>2. Offenlegung nach § 25 MedienG (Blattlinie)</h2>
<p><strong>Medieninhaber:</strong> <span class="fill">[Firmenwortlaut]</span>, Sitz in <span class="fill">[Ort]</span>.<br>
<strong>Vertretungsbefugte Organe:</strong> <span class="fill">[Geschäftsführer / Vorstand]</span>.<br>
<strong>Grundlegende Richtung (Blattlinie):</strong> Information über Waren, Dienstleistungen und Unternehmensaktivitäten der <span class="fill">[Firmenwortlaut]</span>.</p>
<h2>3. Verbraucherstreitbeilegung</h2>
<p>Verbraucher haben die Möglichkeit, Beschwerden an die Online-Streitbeilegungsplattform der EU oder direkt an unsere oben angegebene E-Mail-Adresse zu richten.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "Datenschutzerklaerung_DSGVO_DSG_TKG.html".to_string(),
                render_legal_doc(
                    "Datenschutzerklärung (Österreich — DSGVO / DSG / TKG 2021)",
                    "Art. 13, 14 DSGVO, österreichisches DSG & § 165 Abs. 3 TKG 2021",
                    tax_id,
                    "AT",
                    &format!(
                        r#"{osint_box}
<h2>1. Verantwortlicher</h2>
<p>Verantwortlich für die Datenverarbeitung auf <strong>{domain}</strong> ist:<br>
<span class="fill">[Firmenwortlaut]</span>, <span class="fill">[Anschrift]</span>, E-Mail: <span class="fill">[datenschutz@ihre-domain.at]</span>, UID: {safe_tax}.</p>
<h2>2. Zwecke, Datenarten und Rechtsgrundlagen</h2>
<table>
  <tr><th>Verarbeitung</th><th>Datenarten</th><th>Rechtsgrundlage</th><th>Speicherdauer</th></tr>
  <tr><td>Server-Logfiles &amp; IT-Sicherheit</td><td>IP-Adresse, Zeitstempel, Browser</td><td>Art. 6 Abs. 1 lit. f DSGVO</td><td>Max. 14–30 Tage</td></tr>
  <tr><td>Kontaktformular / E-Mail-Anfragen</td><td>Name, E-Mail, Nachrichteninhalt</td><td>Art. 6 Abs. 1 lit. b / f DSGVO</td><td>6 Monate nach Abschluss</td></tr>
  <tr><td>Vertragsabwicklung &amp; Buchhaltung</td><td>Stamm-, Vertrags- &amp; Zahlungsdaten</td><td>Art. 6 Abs. 1 lit. b &amp; c DSGVO (§ 132 BAO)</td><td>7 Jahre (§ 132 BAO)</td></tr>
  <tr><td>Cookies &amp; Analyse-Skripte</td><td>Geräte-IDs, Nutzungsdaten</td><td>Art. 6 Abs. 1 lit. a DSGVO &amp; § 165 Abs. 3 TKG 2021</td><td>Bis Widerruf</td></tr>
</table>
<h2>3. Cookies, Tracker &amp; Drittlandtransfers</h2>
<p>Technisch nicht notwendige Cookies sowie Analyse- oder Marketing-Skripte werden erst nach Ihrer ausdrücklichen Einwilligung über unser Consent-Management-System geladen (§ 165 Abs. 3 TKG 2021). Bei Einbindung von US-Dienstleistern erfolgt die Übermittlung ausschließlich auf Basis des EU-US Data Privacy Frameworks (DPF) oder von EU-Standardvertragsklauseln (Art. 46 DSGVO). Schriftarten (Webfonts) sind lokal zu hosten.</p>
<h2>4. Ihre Betroffenenrechte &amp; Aufsichtsbehörde</h2>
<p>Ihnen stehen die Rechte auf Auskunft (Art. 15), Berichtigung (Art. 16), Löschung (Art. 17), Einschränkung (Art. 18), Datenübertragbarkeit (Art. 20) und Widerspruch (Art. 21 DSGVO) zu. Zudem besteht ein Beschwerderecht bei der <strong>Österreichischen Datenschutzbehörde (DSB)</strong>, Barichgasse 40–42, 1030 Wien (dsb@dsb.gv.at).</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "VVT_und_AVV_Paket_DSB.html".to_string(),
                render_legal_doc(
                    "Verzeichnis von Verarbeitungstätigkeiten (VVT) & AVV-Register",
                    "Art. 30 & Art. 28 DSGVO",
                    tax_id,
                    "AT",
                    &format!(
                        r#"<h2>1. Verarbeitungsverzeichnis (VVT) — {employees} Arbeitnehmer:innen</h2>
<table>
  <tr><th>Nr.</th><th>Tätigkeit</th><th>Betroffene</th><th>Rechtsgrundlage</th><th>Empfänger / AVV</th><th>Löschfrist</th></tr>
  <tr><td>V-01</td><td>Kunden- &amp; Vertragsverwaltung (CRM)</td><td>B2B/B2C-Kunden</td><td>Art. 6 Abs. 1 lit. b</td><td>Steuerberatung, CRM-Anbieter</td><td>7 Jahre (§ 132 BAO)</td></tr>
  <tr><td>V-02</td><td>Lohn- &amp; Gehaltsverrechnung</td><td>Mitarbeitende ({employees})</td><td>Art. 6 Abs. 1 lit. b &amp; c</td><td>ÖGK, Finanzamt, Lohnbüro</td><td>7–30 Jahre (BAO/ASVG)</td></tr>
  <tr><td>V-03</td><td>Website-Betrieb &amp; E-Mail-Hosting</td><td>Besucher, Kontakte</td><td>Art. 6 Abs. 1 lit. f</td><td>Webhoster (AVV Pflicht)</td><td>14–30 Tage (Logs)</td></tr>
  <tr><td>V-04</td><td>Bewerbermanagement</td><td>Bewerber:innen</td><td>Art. 6 Abs. 1 lit. b / f</td><td>HR-System / intern</td><td>6–7 Monate (§ 15 GlBG)</td></tr>
  <tr><td>V-05</td><td>Buchhaltung &amp; Rechnungslegung</td><td>Kunden, Lieferanten</td><td>Art. 6 Abs. 1 lit. c</td><td>Banken, Steuerberater</td><td>7 Jahre (§ 132 BAO)</td></tr>
</table>
<h2>2. Pflicht-Checkliste Auftragsverarbeiterverträge (AVV nach Art. 28 DSGVO)</h2>
<table>
  <tr><th>Dienstleister / Kategorie</th><th>Anbietername</th><th>Serverstandort</th><th>AVV signiert?</th><th>Prüfdatum</th></tr>
  <tr><td>Website- &amp; Mail-Hosting</td><td><span class="fill">[Anbieter]</span></td><td>EU / EWR</td><td>[ ] Ja &nbsp; [ ] Offen</td><td><span class="fill">[TT.MM.JJJJ]</span></td></tr>
  <tr><td>Cloud-Speicher / Office</td><td><span class="fill">[Microsoft 365 / Google]</span></td><td>EU / DPF</td><td>[ ] Ja &nbsp; [ ] Offen</td><td><span class="fill">[TT.MM.JJJJ]</span></td></tr>
  <tr><td>Steuerberatung / Lohnverrechnung</td><td><span class="fill">[Kanzlei]</span></td><td>Österreich</td><td>[ ] Ja &nbsp; [ ] Offen</td><td><span class="fill">[TT.MM.JJJJ]</span></td></tr>
  <tr><td>CRM / Newsletter / Payment</td><td><span class="fill">[Stripe / CRM]</span></td><td>EU / DPF</td><td>[ ] Ja &nbsp; [ ] Offen</td><td><span class="fill">[TT.MM.JJJJ]</span></td></tr>
</table>
<h2>3. Data-Breach-Prozess (Art. 33 DSGVO — 72-Stunden-Frist)</h2>
<ol>
  <li>Sofortige Eindämmung des Vorfalls und Sicherung von Logdaten (IT-Verantwortlicher).</li>
  <li>Risikobewertung binnen 24 Stunden: Sind besondere Datenkategorien oder Zugangsdaten betroffen?</li>
  <li>Meldung an die DSB (dsb.gv.at) binnen <strong>72 Stunden</strong> sowie Dokumentation im internen Vorfallsregister.</li>
</ol>"#
                    ),
                ),
            ));

            raw_docs.push((
                "Arbeitsplatzevaluierung_ASchG_und_AZG.html".to_string(),
                render_legal_doc(
                    "Arbeitsplatzevaluierung (§§ 4, 5 ASchG) & Arbeitszeit-Protokoll (§ 26 AZG)",
                    "§§ 4, 5 ASchG, § 26 AZG & GlBG",
                    tax_id,
                    "AT",
                    &format!(
                        r#"<h2>1. Sicherheits- &amp; Gesundheitsschutzdokument (Plantilla: {employees} Mitarbeitende)</h2>
<p>Gemäß §§ 4 und 5 ASchG sind physische und arbeitsbedingte psychische Belastungen systematisch zu ermitteln, zu beurteilen und Maßnahmen festzulegen.</p>
<table>
  <tr><th>Gefährdungsbereich</th><th>Prüfpunkt (ASchG / AUVA)</th><th>Status</th><th>Maßnahme &amp; Termin</th></tr>
  <tr><td>Bildschirmarbeit &amp; Ergonomie</td><td>Beleuchtung, Bürostühle, Pausenregelung (BS-V)</td><td>[ ] OK &nbsp; [ ] Maßnahme</td><td><span class="fill">[Eintragen]</span></td></tr>
  <tr><td>Psychische Belastungen</td><td>Arbeitsmenge, Unterbrechungen, klare Zuständigkeiten</td><td>[ ] OK &nbsp; [ ] Maßnahme</td><td><span class="fill">[Eintragen]</span></td></tr>
  <tr><td>Brandschutz &amp; Erste Hilfe</td><td>Fluchtwege frei, Feuerlöscher geprüft, Ersthelfer benannt</td><td>[ ] OK &nbsp; [ ] Maßnahme</td><td><span class="fill">[Eintragen]</span></td></tr>
  <tr><td>Elektrische Betriebsmittel</td><td>Wiederkehrende Prüfung ortsveränderlicher Geräte (ÖVE)</td><td>[ ] OK &nbsp; [ ] Maßnahme</td><td><span class="fill">[Eintragen]</span></td></tr>
</table>
<h2>2. Arbeitszeitaufzeichnung (§ 26 AZG)</h2>
<div class="box">
  <p><strong>Verbindliche Regelung:</strong> Jeder Arbeitnehmer erfasst täglich Arbeitsbeginn, Arbeitsende sowie Lage und Dauer der Ruhepausen (mind. 30 Min. ab 6 Stunden). Die Aufzeichnungen werden monatlich geprüft und dem Arbeitsinspektorat auf Verlangen vorgelegt.</p>
</div>
<h2>3. Gleichbehandlung &amp; Antidiskriminierung (GlBG)</h2>
<p>Stellenausschreibungen enthalten stets das kollektivvertragliche Mindestentgelt sowie geschlechtsneutrale Formulierungen. Interne Ansprechstelle für Beschwerden: <span class="fill">[Name / E-Mail]</span>.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "WiEReG_und_BAO_Archivierungsrichtlinie.html".to_string(),
                render_legal_doc(
                    "WiEReG-Prüfprotokoll & 7-Jahres-Archivierung (BAO / UGB)",
                    "WiEReG, §§ 131, 132 BAO & § 212 UGB",
                    tax_id,
                    "AT",
                    r#"<h2>1. Jährliche WiEReG-Sorgfaltspflicht</h2>
<p>Rechtsträger in Österreich müssen ihre wirtschaftlichen Eigentümer (direkte/indirekte Beteiligung &gt; 25 % oder oberste Führungsebene) mindestens einmal jährlich überprüfen und Änderungen binnen 4 Wochen über das USP-Portal an das BMF melden.</p>
<table>
  <tr><th>Prüfschritt</th><th>Nachweis / Dokument</th><th>Verantwortlich</th><th>Status</th></tr>
  <tr><td>Eigentümerstruktur prüfen</td><td>Aktueller Firmenbuchauszug &amp; Anteilseignerliste</td><td>Geschäftsführung</td><td>[ ] Geprüft</td></tr>
  <tr><td>USP-Meldung abgleichen</td><td>WiEReG-Auszug / Meldebestätigung</td><td>Steuerberatung / GF</td><td>[ ] Aktuell</td></tr>
</table>
<h2>2. Aufbewahrungsfristen nach BAO &amp; UGB</h2>
<table>
  <tr><th>Dokumentenart</th><th>Mindestfrist</th><th>Rechtsgrundlage</th></tr>
  <tr><td>Bücher, Aufzeichnungen, Belege, E-Rechnungen (ebInterface)</td><td><strong>7 Jahre</strong> (ab Schluss des Kalenderjahres)</td><td>§ 132 BAO / § 212 UGB</td></tr>
  <tr><td>Grundstücksbezogene Unterlagen (Vorsteuerberichtigung)</td><td><strong>22 Jahre</strong></td><td>§ 18 Abs. 10 UStG</td></tr>
  <tr><td>Unterlagen anhängiger Abgabenverfahren</td><td>Bis rechtskräftiger Abschluss</td><td>§ 132 Abs. 1 BAO</td></tr>
</table>"#,
                ),
            ));

            if osint.is_ecommerce {
                raw_docs.push((
                    "FAGG_Ruecktrittsbelehrung_und_VerpackVO.html".to_string(),
                    render_legal_doc(
                        "FAGG-Rücktrittsbelehrung & VerpackVO-Checkliste",
                        "§§ 4, 11 FAGG, PrAG & VerpackVO",
                        tax_id,
                        "AT",
                        r#"<h2>1. Muster-Rücktrittsbelehrung für Verbraucher (14 Tage)</h2>
<div class="box">
  <p><strong>Rücktrittsrecht:</strong> Sie haben das Recht, binnen vierzehn Tagen ohne Angabe von Gründen diesen Vertrag zu widerrufen. Die Frist beträgt vierzehn Tage ab dem Tag, an dem Sie oder ein von Ihnen benannter Dritter die Waren in Besitz genommen haben.</p>
  <p>Um Ihr Rücktrittsrecht auszuüben, informieren Sie uns (<span class="fill">[Firmenwortlaut, Anschrift, E-Mail]</span>) mittels einer eindeutigen Erklärung über Ihren Entschluss.</p>
</div>
<h2>2. Verpackungsverordnung (VerpackVO)</h2>
<p>Online-Händler müssen sämtliche in Österreich in Verkehr gesetzte Versandverpackungen bei einem genehmigten Sammel- und Verwertungssystem (z. B. ARA, Reclay, Interzero) lizenzieren. Lizenznummer: <span class="fill">[Vertrags-/Lizenznummer]</span>.</p>"#,
                    ),
                ));
            }
            if employees >= 10 {
                raw_docs.push((
                    "Telearbeitsgesetz_und_BaFG_Compliance.html".to_string(),
                    render_legal_doc(
                        "Telearbeitsvereinbarung (2025) & BaFG-Barrierefreiheitserklärung",
                        "Telearbeitsgesetz 2025, §§ 73–79 ASchG & BaFG",
                        tax_id,
                        "AT",
                        r#"<h2>1. Rahmenvereinbarung Telearbeit (Telearbeitsgesetz)</h2>
<ul>
  <li><strong>Örtlichkeit:</strong> Telearbeit erfolgt an der Wohnadresse oder an vereinbarten Örtlichkeiten im Inland (Unfallversicherungsschutz im engeren Sinne beachten).</li>
  <li><strong>Arbeitsmittel &amp; IT-Sicherheit:</strong> Dienstgeräte sind verschlüsselt (BitLocker/FileVault), VPN ist verpflichtend, Bildschirmsperre nach max. 5 Minuten.</li>
  <li><strong>Auflösung:</strong> Beendigung aus wichtigem Grund mit einer Frist von einem Monat zum Monatsletzten.</li>
</ul>
<h2>2. BaFG-Barrierefreiheitserklärung (ab 10 Beschäftigten)</h2>
<p>Erklärung über die Konformität der digitalen Dienste mit den Anforderungen des Barrierefreiheitsgesetzes (WCAG 2.1 AA), inkl. Kontaktstelle für Barrieremeldungen: <span class="fill">[barrierefreiheit@ihre-domain.at]</span>.</p>"#,
                    ),
                ));
            }
            if employees >= 50 {
                raw_docs.push((
                    "HSchG_Hinweisgebersystem_und_NISG.html".to_string(),
                    render_legal_doc(
                        "Interne Meldestelle (HSchG) & NIS2-Governance (NISG)",
                        "§ 11 HSchG & NIS2 / NISG",
                        tax_id,
                        "AT",
                        r#"<h2>1. Verfahrensordnung der internen Meldestelle (§ 11 HSchG)</h2>
<ul>
  <li><strong>Vertraulichkeit:</strong> Wahrung der Identität von Hinweisgeber:innen und betroffenen Personen (§ 7 HSchG).</li>
  <li><strong>Fristen:</strong> Eingangsbestätigung binnen <strong>7 Kalendertagen</strong>; Rückmeldung über Folgemaßnahmen binnen <strong>3 Monaten</strong>.</li>
  <li><strong>Zuständige Stelle:</strong> <span class="fill">[Interne Compliance-Stelle / Externer Ombudsmann]</span>.</li>
</ul>
<h2>2. Cybersicherheits-Governance (NIS2 / NISG)</h2>
<p>Verpflichtende Risikomanagementmaßnahmen: Multi-Faktor-Authentifizierung (MFA), Offline-Backups, Patch-Management, Lieferkettensicherheit und 24h-Frühwarnung bei erheblichen Sicherheitsvorfällen.</p>"#,
                    ),
                ));
            }
        }
        "CH" => {
            raw_docs.push((
                "Impressum_Art3_UWG.html".to_string(),
                render_legal_doc(
                    "Impressum für den elektronischen Geschäftsverkehr (Schweiz)",
                    "Art. 3 Abs. 1 lit. s UWG & Art. 954a OR",
                    tax_id,
                    "CH",
                    &format!(
                        r#"{osint_box}
<h2>1. Verbindliche Anbieterkennzeichnung (Copy-Paste für {domain})</h2>
<div class="box">
  <p><strong><span class="fill">[Firmenname gemäss Handelsregister, z. B. Muster AG / GmbH]</span></strong><br>
  <span class="fill">[Strasse, Hausnummer]</span><br>
  <span class="fill">[PLZ, Ort]</span>, Schweiz</p>
  <p><strong>Kontakt:</strong><br>
  E-Mail: <span class="fill">[info@ihre-domain.ch]</span><br>
  Telefon: <span class="fill">[+41 ...]</span><br>
  Website: {domain}</p>
  <p><strong>Handelsregister &amp; UID:</strong><br>
  UID-Nummer: <strong>{safe_tax}</strong><br>
  Handelsregisteramt: <span class="fill">[Kanton Zürich / Bern / Genf ...]</span><br>
  Vertretungsberechtigte Personen: <span class="fill">[Verwaltungsrat / Geschäftsführung]</span></p>
</div>
<h2>2. Haftungsausschluss &amp; Urheberrechte</h2>
<p>Die Inhalte dieser Website werden mit grösstmöglicher Sorgfalt erstellt. Für die Richtigkeit, Vollständigkeit und Aktualität wird keine Gewähr übernommen. Sämtliche Urheber- und Markenrechte verbleiben bei der <span class="fill">[Firmenname]</span>.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "Datenschutzerklaerung_nDSG_Art19_Art16.html".to_string(),
                render_legal_doc(
                    "Datenschutzerklärung nach Schweizer nDSG",
                    "Art. 19, Art. 16, Art. 21 & Art. 60–63 nDSG",
                    tax_id,
                    "CH",
                    &format!(
                        r#"{osint_box}
<div class="warn"><strong>Wichtiger Hinweis (Art. 60 nDSG):</strong> Die vorsätzliche Verletzung der Informationspflichten (Art. 19 nDSG) kann in der Schweiz mit einer <strong>persönlichen Busse bis CHF 250'000</strong> gegen verantwortliche Führungspersonen geahndet werden.</div>
<h2>1. Verantwortliche Stelle</h2>
<p><span class="fill">[Firmenname]</span>, <span class="fill">[Anschrift, Schweiz]</span>, E-Mail: <span class="fill">[datenschutz@ihre-domain.ch]</span>, UID: {safe_tax}.</p>
<h2>2. Bearbeitete Personendaten &amp; Zwecke</h2>
<ul>
  <li><strong>Website-Betrieb (Logfiles):</strong> IP-Adresse, Datum, Uhrzeit, Browser-Informationen zur Sicherstellung der IT-Sicherheit (Art. 8 nDSG).</li>
  <li><strong>Kontakt- &amp; Vertragsdaten:</strong> Name, E-Mail, Telefonnummer, Rechnungsdaten zur Angebotserstellung und Vertragserfüllung.</li>
  <li><strong>Automatisierte Einzelentscheidungen (Art. 21 nDSG):</strong> Sofern KI- oder Scoring-Systeme eingesetzt werden, werden betroffene Personen vorgängig informiert.</li>
</ul>
<h2>3. Bekanntgabe von Personendaten ins Ausland (Art. 16 nDSG)</h2>
<p>Personendaten werden grundsätzlich in der Schweiz sowie im EU/EWR-Raum (angemessenes Datenschutzniveau gemäss Anhang 1 DSV) bearbeitet. Bei Einsatz von US-Dienstleistern (z. B. Cloud, Analyse, Payment) erfolgt die Übermittlung auf Basis des <strong>Swiss-US Data Privacy Frameworks</strong> oder genehmigter Standardvertragsklauseln (SCC) inkl. Schweizer Zusatz.</p>
<h2>4. Rechte der betroffenen Personen</h2>
<p>Sie haben das Recht auf Auskunft (Art. 25 nDSG), Berichtigung (Art. 32 nDSG), Löschung sowie Datenherausgabe (Art. 28 nDSG). Aufsichtsbehörde ist der Eidgenössische Datenschutz- und Öffentlichkeitsbeauftragte (EDÖB, Feldeggweg 1, 3003 Bern).</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "Bearbeitungsverzeichnis_und_ADV_nDSG.html".to_string(),
                render_legal_doc(
                    "Bearbeitungsverzeichnis (Art. 12 nDSG), ADV-Check & Meldeprozess",
                    "Art. 9, Art. 12, Art. 24 & Art. 61 nDSG",
                    tax_id,
                    "CH",
                    &format!(
                        r#"<h2>1. Verzeichnis der Bearbeitungstätigkeiten (Art. 12 nDSG) — {employees} Mitarbeitende</h2>
<table>
  <tr><th>Nr.</th><th>Bearbeitungstätigkeit</th><th>Zweck</th><th>Empfänger / Länder</th><th>Aufbewahrung</th></tr>
  <tr><td>CH-01</td><td>Kunden- &amp; Mandantenverwaltung</td><td>Vertragserfüllung</td><td>Schweiz / EU</td><td>10 Jahre (Art. 958f OR)</td></tr>
  <tr><td>CH-02</td><td>Personal- &amp; Lohnbuchhaltung</td><td>Arbeitsvertrag / AHV / SUVA</td><td>AHV, SUVA, Treuhänder (CH)</td><td>10 Jahre (OR)</td></tr>
  <tr><td>CH-03</td><td>Website &amp; Kommunikation</td><td>Aussendarstellung, Support</td><td>Hoster (CH / EU)</td><td>Max. 30 Tage (Logs)</td></tr>
  <tr><td>CH-04</td><td>Buchführung &amp; MWST</td><td>Gesetzliche Pflicht</td><td>ESTV, Revisionsstelle (CH)</td><td>10 Jahre (GeBüV)</td></tr>
</table>
<h2>2. Auftragsbearbeitungsverträge (ADV — Art. 9 &amp; 61 lit. b nDSG)</h2>
<p>Vor dem Einsatz externer Cloud-, IT- oder Treuhandpartner muss vertraglich sichergestellt sein, dass der Auftragsbearbeiter die Daten nur wie vereinbart bearbeitet und die Datensicherheit (Art. 8 nDSG / DSV) gewährleistet.</p>
<h2>3. Meldung von Datensicherheitsverletzungen (Art. 24 nDSG)</h2>
<p>Verletzungen der Datensicherheit, die voraussichtlich zu einem hohen Risiko für die Persönlichkeit oder Grundrechte führen, sind dem <strong>EDÖB so rasch als möglich</strong> über das offizielle Meldeportal (databreach.edoeb.admin.ch) zu melden.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "EKAS_6508_und_Arbeitszeiterfassung_ArG.html".to_string(),
                render_legal_doc(
                    "Arbeitssicherheit (EKAS 6508) & Arbeitszeiterfassung (Art. 46 ArG)",
                    "Art. 6 & Art. 46 ArG, Art. 11a VUV (EKAS 6508)",
                    tax_id,
                    "CH",
                    &format!(
                        r#"<h2>1. Sicherheitskonzept nach EKAS-Richtlinie 6508 ({employees} Mitarbeitende)</h2>
<table>
  <tr><th>Element (EKAS 10-Punkte)</th><th>Umsetzungsnachweis im Betrieb</th><th>Verantwortlich</th><th>Status</th></tr>
  <tr><td>1. Sicherheitsleitbild &amp; Ziele</td><td>Schriftliche Verpflichtung der Geschäftsleitung</td><td>Geschäftsleitung</td><td>[ ] Umgesetzt</td></tr>
  <tr><td>2. Sicherheitsorganisation (KOPAS)</td><td>Benennung Kontaktperson Arbeitssicherheit: <span class="fill">[Name]</span></td><td>KOPAS</td><td>[ ] Benannt</td></tr>
  <tr><td>3. Gefährdungsermittlung</td><td>Checkliste Büro / Betrieb / psychosoziale Risiken</td><td>KOPAS / ASA</td><td>[ ] Geprüft</td></tr>
  <tr><td>4. Notfallorganisation</td><td>Notfallnummern, Erste-Hilfe-Material, Evakuierung</td><td>KOPAS</td><td>[ ] Aktuell</td></tr>
</table>
<h2>2. Arbeitszeiterfassung (Art. 46 ArG &amp; Art. 73 ArGV 1)</h2>
<p>Der Arbeitgeber führt für alle dem Arbeitsgesetz unterstellten Mitarbeitenden eine lückenlose Dokumentation über geleistete tägliche und wöchentliche Arbeitszeit, Ausgleichs- und Überzeitarbeit sowie Pausen von mindestens einer halben Stunde. Aufbewahrungsfrist: <strong>5 Jahre</strong>.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "GeBueV_10_Jahres_Archivierungsrichtlinie.html".to_string(),
                render_legal_doc(
                    "Revisionssichere 10-Jahres-Archivierung (GeBüV / OR)",
                    "Art. 957, Art. 958f OR & Geschäftsbücherverordnung (GeBüV)",
                    tax_id,
                    "CH",
                    r#"<h2>1. Gesetzliche Aufbewahrungspflicht (10 Jahre)</h2>
<p>Geschäftsbücher, Buchungsbelege, Geschäftsbericht und Revisionsbericht sind während <strong>10 Jahren</strong> ab Ablauf des Geschäftsjahres revisionssicher aufzubewahren (Art. 958f OR).</p>
<h2>2. Technische Anforderungen nach GeBüV</h2>
<ul>
  <li><strong>Integrität:</strong> Unveränderbare Datenträger oder elektronische Signaturen / Zeitstempel-Verfahren.</li>
  <li><strong>Zugriffskontrolle:</strong> Dokumentierte Berechtigungen und Protokollierung von Zugriffen.</li>
  <li><strong>Verfügbarkeit:</strong> Regelmässige Prüfung der Lesbarkeit und georedundante Backups in der Schweiz.</li>
</ul>"#,
                ),
            ));

            if osint.is_ecommerce {
                raw_docs.push((
                    "UWG_PBV_Ecommerce_Transparenz.html".to_string(),
                    render_legal_doc(
                        "E-Commerce-Compliance (UWG & Preisbekanntgabeverordnung PBV)",
                        "Art. 3 Abs. 1 lit. s UWG & PBV",
                        tax_id,
                        "CH",
                        r#"<h2>Pflichten im Schweizer Online-Handel</h2>
<ul>
  <li><strong>Preistransparenz (PBV):</strong> Endpreise in <strong>CHF</strong> inkl. MWST und aller obligatorischen Zuschläge.</li>
  <li><strong>Bestellschritte (Art. 3 UWG):</strong> Klare Darstellung der technischen Schritte, Korrekturmöglichkeit vor Abschluss und unverzügliche Bestellbestätigung per E-Mail.</li>
  <li><strong>AGB &amp; Rückgabe:</strong> Klar verlinkte AGB inkl. freiwilliger Rückgaberegelung (in der Schweiz besteht kein allgemeines gesetzliches Widerrufsrecht im Online-Handel).</li>
</ul>"#,
                    ),
                ));
            }
            if employees >= 10 {
                raw_docs.push((
                    "Verzeichnis_Wirtschaftlich_Berechtigte_OR_und_HomeOffice.html".to_string(),
                    render_legal_doc(
                        "Verzeichnis wirtschaftlich Berechtigter & Home-Office-Reglement",
                        "Art. 697j / 790a OR & Art. 328b OR",
                        tax_id,
                        "CH",
                        r#"<h2>1. Verzeichnis der wirtschaftlich berechtigten Personen (AG / GmbH)</h2>
<table>
  <tr><th>Vor- &amp; Nachname</th><th>Wohnadresse</th><th>Anteil (%)</th><th>Meldedatum</th><th>Nachweis</th></tr>
  <tr><td><span class="fill">[Name]</span></td><td><span class="fill">[Adresse]</span></td><td><span class="fill">[z. B. 50%]</span></td><td><span class="fill">[TT.MM.JJJJ]</span></td><td>Pass/ID-Kopie</td></tr>
</table>
<h2>2. Home-Office- &amp; IT-Nutzungsreglement (Art. 328b OR)</h2>
<p>Regelt Arbeitszeiterfassung im Home-Office, Vertraulichkeit am häuslichen Arbeitsplatz, Verbot privater Cloud-Dienste für Geschäftsdaten sowie Festplattenverschlüsselung und 2FA.</p>"#,
                    ),
                ));
            }
            if employees >= 25 {
                raw_docs.push((
                    "DSFA_Vorlage_Art22_nDSG.html".to_string(),
                    render_legal_doc(
                        "Datenschutz-Folgenabschätzung (DSFA — Art. 22 nDSG)",
                        "Art. 22 & Art. 23 nDSG",
                        tax_id,
                        "CH",
                        r#"<h2>Strukturierte DSFA-Prüfung (Art. 22 nDSG)</h2>
<ol>
  <li><strong>Beschreibung der geplanten Bearbeitung:</strong> System, Datenkategorien, betroffene Personen, Auslandsbezug.</li>
  <li><strong>Risikobewertung:</strong> Eintrittswahrscheinlichkeit und Schwere möglicher Persönlichkeitsverletzungen.</li>
  <li><strong>Schutzmassnahmen (TOMs):</strong> Pseudonymisierung, Verschlüsselung, Zugriffsbegrenzung, Löschfristen.</li>
  <li><strong>Konsultation EDÖB (Art. 23 nDSG):</strong> Erforderlich, falls trotz Schutzmassnahmen ein hohes Restrisiko verbleibt.</li>
</ol>"#,
                    ),
                ));
            }
        }
        _ => {
            // DE (Alemania)
            raw_docs.push((
                "Impressum_Paragraph5_DDG.html".to_string(),
                render_legal_doc(
                    "Abmahnsicheres Impressum (Deutschland)",
                    "§ 5 Digitale-Dienste-Gesetz (DDG) & § 18 Abs. 2 MStV",
                    tax_id,
                    "DE",
                    &format!(
                        r#"{osint_box}
<h2>1. Verbindliche Anbieterkennzeichnung (Copy-Paste für {domain})</h2>
<div class="box">
  <p><strong>Angaben gemäß § 5 DDG</strong></p>
  <p><strong><span class="fill">[Firmenname inkl. Rechtsform, z. B. Muster GmbH]</span></strong><br>
  <span class="fill">[Straße und Hausnummer — kein Postfach]</span><br>
  <span class="fill">[PLZ und Ort]</span>, Deutschland</p>
  <p><strong>Vertreten durch:</strong><br>
  Geschäftsführer: <span class="fill">[Vorname Nachname]</span></p>
  <p><strong>Kontakt:</strong><br>
  Telefon: <span class="fill">[+49 ...]</span><br>
  E-Mail: <span class="fill">[kontakt@ihre-domain.de]</span><br>
  Website: {domain}</p>
  <p><strong>Registereintrag:</strong><br>
  Eintragung im Handelsregister.<br>
  Registergericht: <span class="fill">[Amtsgericht ...]</span><br>
  Registernummer: <span class="fill">[HRB 12345]</span></p>
  <p><strong>Umsatzsteuer-ID:</strong><br>
  Umsatzsteuer-Identifikationsnummer gemäß § 27 a Umsatzsteuergesetz: <strong>{safe_tax}</strong></p>
  <p><strong>Redaktionell verantwortlich gemäß § 18 Abs. 2 MStV:</strong><br>
  <span class="fill">[Vorname Nachname, Anschrift wie oben]</span></p>
</div>
<h2>2. Verbraucherstreitbeilegung (§ 36 VSBG)</h2>
<p>Wir sind nicht bereit oder verpflichtet, an Streitbeilegungsverfahren vor einer Verbraucherschlichtungsstelle teilzunehmen.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "Datenschutzerklaerung_DSGVO_TDDDG.html".to_string(),
                render_legal_doc(
                    "Datenschutzerklärung (Deutschland — DSGVO & § 25 TDDDG)",
                    "Art. 13, 14 DSGVO & § 25 TDDDG",
                    tax_id,
                    "DE",
                    &format!(
                        r#"{osint_box}
<h2>1. Verantwortliche Stelle</h2>
<p>Verantwortlich im Sinne der DSGVO für <strong>{domain}</strong> ist:<br>
<span class="fill">[Firmenname]</span>, <span class="fill">[Anschrift]</span>, E-Mail: <span class="fill">[datenschutz@ihre-domain.de]</span>, USt-IdNr.: {safe_tax}.</p>
<h2>2. Übersicht der Datenverarbeitungen</h2>
<table>
  <tr><th>Verarbeitung</th><th>Datenarten</th><th>Rechtsgrundlage</th><th>Speicherdauer</th></tr>
  <tr><td>Webhosting &amp; Server-Logfiles</td><td>IP-Adresse, Zeitstempel, Referrer</td><td>Art. 6 Abs. 1 lit. f DSGVO</td><td>Max. 7–14 Tage</td></tr>
  <tr><td>Kontaktformular / E-Mail</td><td>Name, E-Mail, Anfrageinhalt</td><td>Art. 6 Abs. 1 lit. b / f DSGVO</td><td>Nach Erledigung (max. 6 Mon.)</td></tr>
  <tr><td>Vertrags- &amp; Rechnungsdaten</td><td>Stamm-, Zahlungs- &amp; Steuerdaten</td><td>Art. 6 Abs. 1 lit. b &amp; c DSGVO</td><td>6–10 Jahre (§ 147 AO / § 257 HGB)</td></tr>
  <tr><td>Cookies &amp; Tracking-Skripte</td><td>Online-Kennungen, Nutzungsverhalten</td><td>Art. 6 Abs. 1 lit. a DSGVO &amp; § 25 Abs. 1 TDDDG</td><td>Bis Widerruf im CMP</td></tr>
</table>
<h2>3. Externe Dienste, Google Fonts &amp; Drittlandtransfers</h2>
<p>Zur Vermeidung von Abmahnungen (LG München I, Az. 3 O 17493/20) sind Schriftarten (Google Fonts) ausschließlich lokal auf dem eigenen Server einzubinden. US-Drittanbieter (z. B. YouTube, reCAPTCHA, Meta, HubSpot) dürfen erst nach expliziter Einwilligung über ein Consent-Management-System (CMP) geladen werden.</p>
<h2>4. Betroffenenrechte</h2>
<p>Sie haben das Recht auf Auskunft (Art. 15), Berichtigung (Art. 16), Löschung (Art. 17), Einschränkung (Art. 18), Datenübertragbarkeit (Art. 20), Widerspruch (Art. 21) sowie Beschwerde bei der zuständigen Landesdatenschutzaufsichtsbehörde.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "VVT_AVV_und_Loeschkonzept_DSGVO.html".to_string(),
                render_legal_doc(
                    "Verarbeitungsverzeichnis (VVT), AVV-Register & Löschkonzept",
                    "Art. 30, Art. 28 & Art. 17 DSGVO (DIN 66398)",
                    tax_id,
                    "DE",
                    &format!(
                        r#"<h2>1. Verzeichnis von Verarbeitungstätigkeiten (Art. 30 DSGVO — {employees} Beschäftigte)</h2>
<table>
  <tr><th>Nr.</th><th>Verarbeitungstätigkeit</th><th>Betroffene</th><th>Rechtsgrundlage</th><th>Empfänger</th><th>Löschfrist</th></tr>
  <tr><td>DE-01</td><td>Kunden- &amp; Auftragsverwaltung</td><td>Kunden, Interessenten</td><td>Art. 6 Abs. 1 lit. b</td><td>Steuerberater, CRM</td><td>6–10 Jahre (§ 147 AO)</td></tr>
  <tr><td>DE-02</td><td>Lohn- &amp; Personalverwaltung</td><td>Beschäftigte ({employees})</td><td>§ 26 BDSG / Art. 6 lit. c</td><td>Finanzamt, Krankenkassen</td><td>6–10 Jahre (AO/SGB)</td></tr>
  <tr><td>DE-03</td><td>Website &amp; E-Mail-Kommunikation</td><td>Besucher, Partner</td><td>Art. 6 Abs. 1 lit. f</td><td>Hosting-Provider (AVV)</td><td>7–14 Tage (Logs)</td></tr>
  <tr><td>DE-04</td><td>Bewerbermanagement</td><td>Bewerber</td><td>§ 26 BDSG</td><td>Geschäftsführung / HR</td><td>6 Monate (§ 15 AGG)</td></tr>
</table>
<h2>2. AVV-Kontrollliste (Art. 28 DSGVO)</h2>
<table>
  <tr><th>Kategorie</th><th>Dienstleister</th><th>Drittland (USA)?</th><th>AVV vorhanden?</th><th>Prüfdatum</th></tr>
  <tr><td>Web- &amp; E-Mail-Hosting</td><td><span class="fill">[Anbieter]</span></td><td>Nein (DE/EU)</td><td>[ ] Ja &nbsp; [ ] Offen</td><td><span class="fill">[TT.MM.JJJJ]</span></td></tr>
  <tr><td>Cloud / Office / Backup</td><td><span class="fill">[Anbieter]</span></td><td>[ ] Ja (DPF) [ ] Nein</td><td>[ ] Ja &nbsp; [ ] Offen</td><td><span class="fill">[TT.MM.JJJJ]</span></td></tr>
  <tr><td>Lohnbuchhaltung / DATEV</td><td><span class="fill">[Steuerkanzlei]</span></td><td>Nein (DE)</td><td>[ ] Ja &nbsp; [ ] Offen</td><td><span class="fill">[TT.MM.JJJJ]</span></td></tr>
</table>
<h2>3. Löschkonzept (DIN 66398) &amp; 72h-Meldeprozess (Art. 33 DSGVO)</h2>
<p>Personenbezogene Daten werden nach Ablauf der steuerlichen/handelsrechtlichen Fristen (§ 147 AO, § 257 HGB) quartalsweise geprüft und dokumentiert gelöscht. Datenschutzverletzungen sind binnen <strong>72 Stunden</strong> der zuständigen Landesdatenschutzbehörde zu melden.</p>"#
                    ),
                ),
            ));

            raw_docs.push((
                "GoBD_Verfahrensdokumentation_und_ERechnung.html".to_string(),
                render_legal_doc(
                    "GoBD-Verfahrensdokumentation & E-Rechnungs-Prozess",
                    "§§ 146, 147 AO, BMF-Schreiben GoBD & § 14 UStG (EN 16931)",
                    tax_id,
                    "DE",
                    r#"<h2>1. Beschreibung des digitalen Belegdurchlaufs (GoBD)</h2>
<ol>
  <li><strong>Belegeingang:</strong> Eingehende E-Rechnungen (XRechnung / ZUGFeRD) werden automatisiert im zentralen Rechnungspostfach (<span class="fill">[rechnungen@ihre-domain.de]</span>) empfangen und unverändert im Originalformat archiviert.</li>
  <li><strong>Erfassung &amp; Kontierung:</strong> Übergabe an die Buchhaltungssoftware (<span class="fill">[DATEV / Lexoffice / sevDesk]</span>) mit lückenloser Belegnummerierung.</li>
  <li><strong>Unveränderbarkeit:</strong> Festschreibung der Buchungen innerhalb der gesetzlichen Fristen; revisionssichere Ablage (WORM / DMS).</li>
</ol>
<h2>2. Gesetzliche Aufbewahrungsfristen (§ 147 AO / § 257 HGB)</h2>
<table>
  <tr><th>Unterlagen</th><th>Frist</th><th>Grundlage</th></tr>
  <tr><td>Bücher, Jahresabschlüsse, Buchungsbelege, GoBD-Doku</td><td><strong>10 Jahre</strong> (Buchungsbelege 8 Jahre nach BEG IV)</td><td>§ 147 Abs. 3 AO</td></tr>
  <tr><td>Empfangene &amp; abgesandte Handels-/Geschäftsbriefe</td><td><strong>6 Jahre</strong></td><td>§ 257 Abs. 4 HGB</td></tr>
</table>
<h2>3. Transparenzregister-Prüfung (§§ 18–20 GwG)</h2>
<p>GmbH, UG und AG müssen ihre wirtschaftlich Berechtigten (natürliche Personen mit &gt; 25 % Kapital-/Stimmrechten) aktiv im <strong>Transparenzregister</strong> (transparenzregister.de) eintragen und aktuell halten.</p>"#,
                ),
            ));

            raw_docs.push((
                "Gefaehrdungsbeurteilung_ArbSchG_und_Arbeitszeit.html".to_string(),
                render_legal_doc(
                    "Gefährdungsbeurteilung (§ 5 ArbSchG), Arbeitszeit & AGG",
                    "§§ 5, 6 ArbSchG, § 16 ArbZG & §§ 12, 13 AGG",
                    tax_id,
                    "DE",
                    &format!(
                        r#"<h2>1. Gefährdungsbeurteilung (Plantilla: {employees} Beschäftigte)</h2>
<table>
  <tr><th>Gefährdungsfaktor</th><th>Prüfpunkt (ArbSchG / DGUV)</th><th>Risiko</th><th>Maßnahme &amp; Kontrolle</th></tr>
  <tr><td>Arbeitsplatz &amp; Ergonomie</td><td>Bildschirmarbeitsverordnung, Beleuchtung, Klima</td><td>[ ] Niedrig [ ] Hoch</td><td><span class="fill">[Maßnahme]</span></td></tr>
  <tr><td>Psychische Belastungen</td><td>Arbeitsorganisation, Erreichbarkeit, Führungsverhalten</td><td>[ ] Niedrig [ ] Hoch</td><td><span class="fill">[Maßnahme]</span></td></tr>
  <tr><td>Elektrische Anlagen</td><td>DGUV Vorschrift 3 Prüfung der Betriebsmittel</td><td>[ ] Niedrig [ ] Hoch</td><td><span class="fill">[Prüfdatum]</span></td></tr>
  <tr><td>Brandschutz &amp; Erste Hilfe</td><td>Verbandkasten, Ersthelfer, Unterweisung (jährlich)</td><td>[ ] Niedrig [ ] Hoch</td><td><span class="fill">[Datum]</span></td></tr>
</table>
<h2>2. Systematische Arbeitszeiterfassung (BAG-Beschluss / ArbZG)</h2>
<p>Alle Beschäftigten erfassen Beginn, Ende und Dauer der täglichen Arbeitszeit elektronisch oder schriftlich. Höchstarbeitszeit (8h/Tag, max. 10h mit Ausgleich) und Ruhezeiten (11h) werden überwacht.</p>
<h2>3. AGG-Beschwerdestelle (§ 13 AGG)</h2>
<p>Zuständige interne Beschwerdestelle gegen Benachteiligung am Arbeitsplatz: <span class="fill">[Name / E-Mail]</span>. Jährliche Unterweisung der Belegschaft wird dokumentiert.</p>"#
                    ),
                ),
            ));

            if osint.is_ecommerce {
                raw_docs.push((
                    "Widerrufsbelehrung_AGB_und_LUCID_VerpackG.html".to_string(),
                    render_legal_doc(
                        "E-Commerce-Schutzpaket (Widerruf, Kündigungsbutton & LUCID)",
                        "§ 312g, § 312k BGB, PAngV & § 9 VerpackG",
                        tax_id,
                        "DE",
                        r#"<h2>1. Muster-Widerrufsbelehrung (14 Tage)</h2>
<div class="box">
  <p><strong>Widerrufsrecht:</strong> Sie haben das Recht, binnen vierzehn Tagen ohne Angabe von Gründen diesen Vertrag zu widerrufen. Zur Ausübung informieren Sie uns (<span class="fill">[Firmenname, Anschrift, E-Mail]</span>) mittels eindeutiger Erklärung.</p>
</div>
<h2>2. Pflicht-Checkliste Online-Shop (Deutschland)</h2>
<ul>
  <li><strong>LUCID-Verpackungsregister (§ 9 VerpackG):</strong> Registrierungsnummer <span class="fill">[DE...]</span> + Systembeteiligung (Duales System).</li>
  <li><strong>Kündigungsbutton (§ 312k BGB):</strong> Pflicht bei Dauerschuldverhältnissen/Abos (zweistufiger Ablauf: „Verträge hier kündigen“ → „Jetzt kündigen“).</li>
  <li><strong>PAngV:</strong> Gesamtpreise inkl. MwSt., Grundpreisangabe und transparente Versandkosten vor Checkout.</li>
</ul>"#,
                    ),
                ));
            }
            if employees >= 10 {
                raw_docs.push((
                    "BFSG_Barrierefreiheit_und_ASiG_Betreuung.html".to_string(),
                    render_legal_doc(
                        "BFSG-Barrierefreiheitserklärung & ASiG / DGUV V2 Nachweis",
                        "BFSG (seit Juni 2025), ASiG & DGUV Vorschrift 2",
                        tax_id,
                        "DE",
                        r#"<h2>1. Erklärung zur Barrierefreiheit (BFSG / WCAG 2.1 AA)</h2>
<p>Diese Erklärung beschreibt, wie die digitalen Dienste der <span class="fill">[Firmenname]</span> die Anforderungen des Barrierefreiheitsstärkungsgesetzes (BFSG) erfüllen. Feedback-Kontakt: <span class="fill">[barrierefreiheit@ihre-domain.de]</span>.</p>
<h2>2. Betriebsärztliche &amp; sicherheitstechnische Betreuung (ASiG / DGUV V2)</h2>
<ul>
  <li><strong>Bestellter Betriebsarzt:</strong> <span class="fill">[Name / Dienst]</span></li>
  <li><strong>Fachkraft für Arbeitssicherheit (FaSi):</strong> <span class="fill">[Name / Dienst]</span></li>
  <li><strong>Betreuungsmodell:</strong> Regelbetreuung / Unternehmermodell (Nachweis bei Berufsgenossenschaft).</li>
</ul>"#,
                    ),
                ));
            }
            if employees >= 20 {
                raw_docs.push((
                    "Bestellung_Datenschutzbeauftragter_BDSG.html".to_string(),
                    render_legal_doc(
                        "Bestellungsurkunde Datenschutzbeauftragter (DSB)",
                        "§ 38 Abs. 1 BDSG & Art. 37–39 DSGVO",
                        tax_id,
                        "DE",
                        r#"<h2>Formelle Benennung gemäß § 38 Abs. 1 BDSG</h2>
<div class="box">
  <p>Hiermit bestellt die <span class="fill">[Firmenname]</span> mit Wirkung zum <span class="fill">[Datum]</span>:<br>
  <strong><span class="fill">[Vorname Nachname / Externer DSB-Dienstleister]</span></strong><br>
  E-Mail: <span class="fill">[dsb@ihre-domain.de]</span><br>
  zum betrieblichen Datenschutzbeauftragten (DSB).</p>
</div>
<p>Der DSB ist bei der Erfüllung seiner Aufgaben weisungsfrei (Art. 38 Abs. 3 DSGVO) und unmittelbar der Geschäftsführung unterstellt. Die Kontaktdaten werden der zuständigen Landesdatenschutzbehörde gemeldet und auf der Website veröffentlicht.</p>"#,
                    ),
                ));
            }
            if employees >= 50 {
                raw_docs.push((
                    "HinSchG_Meldestelle_und_NIS2_Governance.html".to_string(),
                    render_legal_doc(
                        "Interne Meldestelle (HinSchG) & NIS2-Risikomanagement (BSIG)",
                        "§ 12 HinSchG & NIS2 / BSIG",
                        tax_id,
                        "DE",
                        r#"<h2>1. Geschäftsordnung Interne Meldestelle (§ 12 HinSchG)</h2>
<ul>
  <li><strong>Meldekanäle:</strong> Vertrauliche E-Mail/Portal (<span class="fill">[hinweis@ihre-domain.de]</span>) sowie persönliche Meldung auf Wunsch.</li>
  <li><strong>Fristen:</strong> Eingangsbestätigung binnen <strong>7 Tagen</strong> (§ 17 Abs. 1 Nr. 1 HinSchG); Rückmeldung binnen <strong>3 Monaten</strong>.</li>
  <li><strong>Schutz vor Repressalien:</strong> Striktes Verbot von Benachteiligungen gegenüber Hinweisgebern (§ 36 HinSchG).</li>
</ul>
<h2>2. NIS2-Cybersicherheits-Governance (BSIG)</h2>
<p>Umsetzung technischer und organisatorischer Maßnahmen (MFA, Backup-Konzept, Incident-Response, Lieferkettensicherheit) sowie 24h-Frühwarnung an das BSI bei erheblichen Sicherheitsvorfällen.</p>"#,
                    ),
                ));
            }
        }
    }

    // Numeración secuencial limpia sin saltos (01_, 02_, 03_, ...)
    raw_docs
        .into_iter()
        .enumerate()
        .map(|(idx, (slug, bytes))| (format!("{:02}_{}", idx + 1, slug), bytes))
        .collect()
}

pub fn build_dach_kit_zip_in_memory(
    jurisdiction: &str,
    tax_id: &str,
    employees: u32,
    osint: &OsintResult,
    company: Option<&DachCompanyInfo>,
    lang: Option<&str>,
    risk_score: u32,
    currency: &str,
    total_fine: f64,
    pdf_findings: &[DachPdfFinding],
) -> Result<(Vec<u8>, String, usize), String> {
    let jur = jurisdiction.trim().to_uppercase();
    let safe_tax: String = tax_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();

    let mut hasher = Sha256::new();
    hasher.update(format!("MALLEN_DACH_KIT_{}::{}:{}:{:.2}", jur, tax_id, employees, total_fine).as_bytes());
    let audit_hash = format!("{:x}", hasher.finalize());

    let pdf_bytes = generate_dach_micro_pdf(
        &jur,
        tax_id,
        company.and_then(|c| c.company_name.as_deref()),
        employees,
        risk_score,
        currency,
        total_fine,
        &audit_hash,
        pdf_findings,
    )?;

    let mut final_entries: Vec<(String, Vec<u8>)> = Vec::new();
    final_entries.push((
        format!("00_VORAB_GUTACHTEN/00_Vorab_Gutachten_{}_{}.pdf", jur, safe_tax),
        pdf_bytes,
    ));

    let ch_lang = lang.unwrap_or("de").trim().to_lowercase();
    let mut docs = if jur == "CH" && (ch_lang.starts_with("fr") || ch_lang.starts_with("it")) {
        crate::engine::rules_dach::kit_ch_i18n::build_ch_docs_i18n(&ch_lang, tax_id, employees, osint)
    } else {
        build_country_docs(&jur, tax_id, employees, osint)
    };

    let reg_name = company.and_then(|c| c.company_name.as_deref()).map(esc_html);
    let reg_addr = company.and_then(|c| c.address.as_deref()).map(esc_html);
    let cname_plain = company.and_then(|c| c.company_name.as_deref());
    let instruments_total = docs.len();
    let mut pdfs_compiled: usize = 0;
    let mut pdf_compile_failures: Vec<String> = Vec::new();

    for (name, bytes) in &mut docs {
        let mut html = String::from_utf8_lossy(bytes).to_string();
        if let Some(ref cname) = reg_name {
            for ph in [
                r#"<span class="fill">[Firmenname inkl. Rechtsform, z. B. Muster GmbH]</span>"#,
                r#"<span class="fill">[Firmenwortlaut inkl. Rechtsform, z. B. Muster GmbH]</span>"#,
                r#"<span class="fill">[Firmenname gemäss Handelsregister, z. B. Muster AG / GmbH]</span>"#,
                r#"<span class="fill">[Firmenname]</span>"#,
                r#"<span class="fill">[Firmenwortlaut]</span>"#,
                r#"<span class="fill">[Raison sociale selon Registre du commerce, p. ex. Exemple SA / Sàrl]</span>"#,
                r#"<span class="fill">[Raison sociale]</span>"#,
                r#"<span class="fill">[Ragione sociale secondo Registro di commercio, es. Esempio SA / Sagl]</span>"#,
                r#"<span class="fill">[Ragione sociale]</span>"#,
            ] {
                html = html.replace(ph, cname);
            }
        }
        if let Some(ref caddr) = reg_addr {
            for ph in [
                r#"<span class="fill">[Anschrift]</span>"#,
                r#"<span class="fill">[Anschrift, Schweiz]</span>"#,
                r#"<span class="fill">[Adresse complète, Suisse]</span>"#,
                r#"<span class="fill">[Indirizzo completo, Svizzera]</span>"#,
            ] {
                html = html.replace(ph, caddr);
            }
        }

        let html_with_canary = crate::engine::bundle_generator::inject_steganographic_canary(
            &html,
            &audit_hash,
            tax_id,
        );
        let html_bytes = html_with_canary.into_bytes();

        if let Some(doc_pdf) = crate::engine::rules_dach::dach_doc_renderer::compile_dach_html_to_typst_pdf(
            &jur,
            &ch_lang,
            tax_id,
            cname_plain,
            name,
            &html_bytes,
            &audit_hash,
        ) {
            let pdf_name = name.replace(".html", ".pdf");
            final_entries.push((format!("01_RECHTSINSTRUMENTE_PDF/{}", pdf_name), doc_pdf));
            pdfs_compiled += 1;
        } else {
            pdf_compile_failures.push(name.clone());
        }

        let word_name = name.replace(".html", "_Editable_Word.html");
        final_entries.push((format!("02_EDITABLE_WORD_HTML/{}", word_name), html_bytes));
    }

    let txt_manifest = format!(
        "FIRMA PERICIAL MALLEN — KRYPTOGRAFISCHES PRUEF- UND INTEGRITAETSMANIFEST (DACH)\r\n\
JURISDIKTION       : {}\r\n\
SPRACHE            : {}\r\n\
UID / STEUERNUMMER : {}\r\n\
UNTERNEHMEN        : {}\r\n\
MITARBEITERZAHL    : {}\r\n\
RISIKOSCORE        : {}/100\r\n\
EXPOSITION         : {:.2} {}\r\n\
PDF_KOMPILIERT     : {}/{}\r\n\
AUDIT_SHA256       : {}\r\n\
ERZEUGT_UTC        : {}\r\n",
        jur,
        ch_lang,
        tax_id,
        cname_plain.unwrap_or("FORMAT_ONLY"),
        employees,
        risk_score,
        total_fine,
        currency,
        pdfs_compiled,
        instruments_total,
        audit_hash,
        Utc::now().to_rfc3339(),
    );
    final_entries.push((
        "00_KRYPTOGRAFISCHES_MANIFEST.txt".to_string(),
        txt_manifest.into_bytes(),
    ));

    let mut leaves: Vec<String> = Vec::with_capacity(final_entries.len());
    let mut file_records = Vec::with_capacity(final_entries.len());
    for (name, bytes) in &final_entries {
        let h = sha256_hex(bytes);
        leaves.push(h.clone());
        file_records.push(serde_json::json!({
            "filename": name,
            "sha256": h,
            "size_bytes": bytes.len(),
        }));
    }
    let merkle_root = compute_merkle_root(&leaves);

    let manifest = serde_json::json!({
        "engine": "Firma Pericial Mallen — DACH 360° Kit (Typst PDF + Word HTML)",
        "jurisdiction": jur,
        "tax_id": tax_id,
        "language": ch_lang,
        "registry_source": company.map(|c| c.source.as_str()).unwrap_or("FORMAT_ONLY"),
        "registry_verified": company.map(|c| c.registry_verified).unwrap_or(false),
        "company_name": cname_plain,
        "employees": employees,
        "risk_score": risk_score,
        "currency": currency,
        "total_estimated_fine": (total_fine * 100.0).round() / 100.0,
        "instruments_total": instruments_total,
        "pdfs_compiled": pdfs_compiled,
        "pdf_compile_failures": pdf_compile_failures,
        "audit_sha256": audit_hash,
        "merkle_root": merkle_root,
        "generated_at_utc": Utc::now().to_rfc3339(),
        "files": file_records,
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("Manifest JSON error: {}", e))?;

    let mut buf = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let zip_now = {
            use chrono::{Datelike as _, Timelike as _};
            let n = chrono::Utc::now();
            zip::DateTime::from_date_and_time(
                n.year() as u16,
                n.month() as u8,
                n.day() as u8,
                n.hour() as u8,
                n.minute() as u8,
                n.second().min(59) as u8,
            )
            .unwrap_or_default()
        };
        let opts = FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip_now);

        for (name, bytes) in &final_entries {
            zip.start_file(name, opts).map_err(|e| format!("ZIP file error: {}", e))?;
            zip.write_all(bytes).map_err(|e| format!("ZIP write error: {}", e))?;
        }
        zip.start_file("MERKLE_MANIFEST.json", opts)
            .map_err(|e| format!("ZIP manifest error: {}", e))?;
        zip.write_all(&manifest_bytes)
            .map_err(|e| format!("ZIP manifest write error: {}", e))?;
        zip.finish().map_err(|e| format!("ZIP finish error: {}", e))?;
    }

    let file_count = final_entries.len() + 1;
    Ok((buf.into_inner(), merkle_root, file_count))
}
