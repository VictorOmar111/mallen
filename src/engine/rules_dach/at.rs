use crate::engine::osint_scanner::OsintResult;
use crate::engine::rules_dach::de::{DachEvalSummary, DachFinding};

pub fn is_valid_at_uid(raw: &str) -> bool {
    let s = raw.trim().to_uppercase();
    s.len() == 11 && s.starts_with("ATU") && s[3..].chars().all(|c| c.is_ascii_digit())
}

fn kmu_multiplier(employees: u32) -> f64 {
    match employees {
        0..=9 => 1.0,
        10..=49 => 1.6,
        50..=249 => 2.8,
        _ => 4.5,
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn push_f(
    list: &mut Vec<DachFinding>,
    code: &str,
    agency: &str,
    title: &str,
    legal_basis: &str,
    severity: &str,
    description: &str,
    est: f64,
    min: f64,
    max: f64,
) {
    list.push(DachFinding {
        code: code.to_string(),
        agency: agency.to_string(),
        title: title.to_string(),
        legal_basis: legal_basis.to_string(),
        severity: severity.to_string(),
        description: description.to_string(),
        estimated_fine_eur: round2(est),
        min_fine_eur: round2(min),
        max_fine_eur: round2(max),
    });
}

pub fn evaluate_austria(
    tax_id: &str,
    osint: &OsintResult,
    employee_count: u32,
) -> DachEvalSummary {
    let mut findings = Vec::new();
    let mult = kmu_multiplier(employee_count);
    let has_domain = osint.domain_found.is_some();
    let site_reachable = has_domain && osint.http_status >= 200 && osint.http_status < 400;

    // === PILAR 1: WEB & OSINT TÉCNICO ===
    if has_domain && !site_reachable {
        push_f(&mut findings, "AT-WEB-00", "Technische OSINT-Prüfung (AT)",
            &format!("Website nicht erreichbar (HTTP {})", osint.http_status),
            "§ 5 ECG / Art. 13 DSGVO", "MEDIO",
            "Die angegebene Domain konnte nicht abgerufen werden. Web-Vektoren wurden nicht verifiziert.",
            0.0, 0.0, 0.0);
    } else if site_reachable {
        if !osint.has_impressum {
            push_f(&mut findings, "AT-ECG-01", "Bezirksverwaltungsbehörde / WKO",
                "Fehlendes Impressum bzw. Offenlegung (§ 5 ECG / § 25 MedienG)",
                "§ 5 ECG, § 25 MedienG & § 14 UGB", "CRÍTICO",
                "Kein direkter Impressum-Link im HTML erkannt. Verwaltungsstrafen nach ECG/MedienG und Abmahnrisiko.",
                1500.0 * mult, 500.0, 20000.0);
        } else if !osint.impressum_reachable {
            push_f(&mut findings, "AT-ECG-01B", "WKO / Bezirksverwaltungsbehörde",
                "Impressum-Zielseite (/impressum) nicht direkt erreichbar",
                "§ 5 Abs. 1 ECG (ständig leicht und unmittelbar zugänglich)", "ALTO",
                "Impressum-Verweis im HTML vorhanden, aber direkter Aufruf von /impressum lieferte keinen HTTP-2xx-Status.",
                800.0 * mult, 300.0, 8000.0);
        }
        if !osint.has_privacy_policy {
            push_f(&mut findings, "AT-DSGVO-02", "Österreichische Datenschutzbehörde (DSB)",
                "Datenschutzerklärung fehlt oder nicht verlinkt",
                "Art. 13, 14 & 83 DSGVO i.V.m. DSG", "CRÍTICO",
                "Kein erkennbarer Link zur Datenschutzerklärung auf der Startseite gefunden.",
                3200.0 * mult, 1500.0, 20000.0);
        }
        if !osint.has_ssl {
            push_f(&mut findings, "AT-DSGVO-03", "Datenschutzbehörde (DSB)",
                "Unzureichende Transportverschlüsselung (TLS)",
                "Art. 32 Abs. 1 DSGVO", if osint.has_form_inputs { "CRÍTICO" } else { "ALTO" },
                "Fehlende oder ungültige SSL/TLS-Verschlüsselung bei der Übertragung personenbezogener Daten.",
                2200.0 * mult, 1000.0, 15000.0);
        }
        if osint.has_trackers && !osint.has_cookie_banner {
            push_f(&mut findings, "AT-TKG-04", "Fernmeldebüro / DSB",
                "Aktive Tracker ohne Einwilligungs-Banner (§ 165 TKG 2021)",
                "§ 165 Abs. 3 TKG 2021 & Art. 6 DSGVO", "ALTO",
                "Tracking-Skripte erkannt, aber kein Consent-Management-System (CMP) im Skript-Tag nachgewiesen.",
                2800.0 * mult, 1000.0, 50000.0);
        }
        if osint.has_external_google_fonts {
            push_f(&mut findings, "AT-DSGVO-05", "Österreichische Datenschutzbehörde (DSB)",
                "Externe Google Fonts ohne lokales Hosting erkannt",
                "Art. 6 Abs. 1 DSGVO i.V.m. DSG", "ALTO",
                "Direkte Einbindung von Google Fonts überträgt IP-Adressen ohne Einwilligung an Drittstaaten-Server.",
                1400.0 * mult, 500.0, 10000.0);
        }
        if !osint.has_hsts || !osint.has_csp {
            push_f(&mut findings, "AT-SEC-06", "DSB / CERT.at",
                "Fehlende HTTP-Sicherheitsheader (HSTS / CSP)",
                "Art. 32 Abs. 1 DSGVO (TOMs)", "MEDIO",
                "Strict-Transport-Security (HSTS) oder Content-Security-Policy (CSP) fehlen oder sind leer.",
                850.0 * mult, 400.0, 5000.0);
        }
    }

    // === PILAR 2: PRIVACIDAD & DATOS ===
    push_f(&mut findings, "AT-DSGVO-07", "Datenschutzbehörde (DSB)",
        "Verzeichnis von Verarbeitungstätigkeiten (VVT)",
        "Art. 30 DSGVO & DSG", "ALTO",
        "Dokumentationspflicht aller Datenverarbeitungen für Behördenprüfungen der DSB.",
        2000.0 * mult, 1000.0, 20000.0);

    push_f(&mut findings, "AT-DSGVO-08", "Datenschutzbehörde (DSB)",
        "Auftragsverarbeiterverträge (AVV) & Drittlandtransfers",
        "Art. 28 & 44 ff. DSGVO", "ALTO",
        "Vertragliche Absicherung aller IT-, Cloud- und Lohnverrechnungs-Dienstleister erforderlich.",
        1800.0 * mult, 900.0, 15000.0);

    push_f(&mut findings, "AT-DSGVO-09", "Datenschutzbehörde (DSB)",
        "Data-Breach-Meldeprozess (72-Stunden-Frist)",
        "Art. 33 & 34 DSGVO", "MEDIO",
        "Strukturierter Prozess zur Meldung von Sicherheitsvorfällen an die DSB innerhalb von 72 Stunden.",
        1200.0 * mult, 500.0, 10000.0);

    // === PILAR 3: FISCAL & MERCANTIL ===
    if !is_valid_at_uid(tax_id) {
        push_f(&mut findings, "AT-USTG-10", "Finanzamt Österreich / Firmenbuch",
            "Österreichische UID-Nummer nicht im Standardformat (ATU + 8 Ziffern)",
            "§ 11 UStG / § 14 UGB", "MEDIO",
            "Für B2B-Rechnungen und das Impressum muss eine gültige UID-Nummer (ATUxxxxxxxx) vorliegen.",
            900.0, 400.0, 5000.0);
    }

    push_f(&mut findings, "AT-BAO-11", "Finanzamt Österreich",
        "Ordnungsmäßige digitale Buchführung & 7-Jahres-Archivierung",
        "§§ 131, 132 BAO & § 212 UGB", "ALTO",
        "Revisionssichere Aufbewahrung elektronischer Belege und Kassen-/ERP-Daten über 7 Jahre.",
        2400.0 * mult, 1000.0, 20000.0);

    push_f(&mut findings, "AT-ERECH-12", "BMF / USP.gv.at",
        "Strukturierte e-Rechnung (ebInterface / Peppol) im B2G/B2B-Verkehr",
        "IKTKonG & § 11 UStG", "MEDIO",
        "Einsatz strukturierter elektronischer Rechnungsformate für öffentliche Auftraggeber und B2B-Prozesse.",
        950.0 * mult, 400.0, 5000.0);

    // === PILAR 4: LABORAL & SEGURIDAD ===
    if employee_count >= 1 {
        push_f(&mut findings, "AT-ASCHG-13", "Arbeitsinspektorat / AUVA",
            "Dokumentierte Arbeitsplatzevaluierung (inkl. psychischer Belastungen)",
            "§§ 4, 5 ArbeitnehmerInnenschutzgesetz (ASchG)", "ALTO",
            "Ab dem ersten Beschäftigten gesetzlich vorgeschriebene Evaluierung physischer und psychischer Belastungen.",
            2500.0 * mult, 1660.0, 16659.0);

        push_f(&mut findings, "AT-AZG-14", "Arbeitsinspektorat",
            "Lückenlose Arbeitszeitaufzeichnungen (§ 26 AZG)",
            "§ 26 Arbeitszeitgesetz (AZG)", "ALTO",
            "Pflicht zur exakten Aufzeichnung von Beginn, Ende und Ruhepausen für jeden Arbeitnehmer.",
            1900.0 * mult, 720.0, 18150.0);

        push_f(&mut findings, "AT-GLBG-15", "Gleichbehandlungsanwaltschaft",
            "Gleichbehandlungs- & Antidiskriminierungs-Compliance",
            "Gleichbehandlungsgesetz (GlBG)", "MEDIO",
            "Pflicht zur Prävention von Diskriminierung und korrekten Gehaltsangaben in Stellenausschreibungen.",
            1000.0 * mult, 360.0, 5000.0);
    }

    if employee_count >= 50 {
        push_f(&mut findings, "AT-HSCHG-16", "Bezirksverwaltungsbehörde / BAK",
            "Internes Hinweisgebersystem nach HSchG",
            "§ 11 HinweisgeberInnenschutzgesetz (HSchG)", "CRÍTICO",
            "Unternehmen ab 50 Arbeitnehmer:innen müssen verpflichtend einen internen Meldekanal nach HSchG betreiben.",
            7000.0 * mult, 4000.0, 40000.0);
    }

    // === PILAR 5: DIGITAL & GOBERNANZA 2025-2026 ===
    if employee_count >= 10 {
        push_f(&mut findings, "AT-BAFG-17", "Sozialministeriumservice",
            "Digitale Barrierefreiheit (BaFG / WCAG 2.1 AA)",
            "Barrierefreiheitsgesetz (BaFG, seit Juni 2025)", "ALTO",
            "Verpflichtende Barrierefreiheit für digitale Dienste und Online-Shops ab 10 Beschäftigten.",
            2400.0 * mult, 1000.0, 80000.0);
    }

    if employee_count >= 50 {
        push_f(&mut findings, "AT-NISG-18", "BMI / Cybersicherheitsbehörde",
            "NIS2-Cybersicherheits-Risikomanagement (NISG)",
            "NIS2-Richtlinie (EU) 2022/2555 / NISG", "CRÍTICO",
            "Umfassende Risikomanagement- und Meldepflichten für mittlere und große Unternehmen.",
            6000.0 * mult, 3000.0, 100000.0);
    }

    push_f(&mut findings, "AT-AIACT-19", "RTR / EU AI Office",
        "KI-Kompetenzpflicht & interne KI-Richtlinie (EU AI Act)",
        "Art. 4 Verordnung (EU) 2024/1689 (EU AI Act)", "MEDIO",
        "Nachweisbare KI-Kompetenz für Mitarbeitende bei geschäftlichem Einsatz von KI-Systemen.",
        1200.0 * mult, 500.0, 15000.0);

    // === PILAR 6: E-COMMERCE, TERCEROS EE.UU., PRIVACIDAD AVANZADA & CORPORATIVO ===
    if site_reachable && osint.is_ecommerce {
        if !osint.has_widerruf {
            push_f(&mut findings, "AT-EC-21", "VKI / Bezirksverwaltungsbehörde",
                "Fehlende Rücktrittsbelehrung im Fernabsatz (FAGG)",
                "§ 4 & § 11 Fern- und Auswärtsgeschäfte-Gesetz (FAGG)", "CRÍTICO",
                "E-Commerce-Signale erkannt, aber kein direkter Link zur Rücktritts-/Widerrufsbelehrung vorhanden.",
                2100.0 * mult, 700.0, 20000.0);
        }
        if !osint.has_agb {
            push_f(&mut findings, "AT-EC-22", "VKI / WKO",
                "Fehlende AGB-Verlinkung & Preisauszeichnung (KSchG / PrAG)",
                "KSchG & Preisauszeichnungsgesetz (PrAG)", "ALTO",
                "Keine klar verlinkten AGB auf der Shop-Startseite erkannt.",
                1300.0 * mult, 500.0, 12000.0);
        }
        push_f(&mut findings, "AT-EC-23", "BMK / Verpackungskoordinierungsstelle",
            "Verpackungsverordnung (VerpackVO) & Lizenzierungspflicht",
            "Verpackungsverordnung (VerpackVO)", "ALTO",
            "Online-Händler in Österreich müssen Versandverpackungen bei einem Sammel- und Verwertungssystem lizenzieren.",
            1900.0 * mult, 800.0, 40000.0);
    }
    if site_reachable && osint.has_us_third_party && !osint.has_cookie_banner {
        push_f(&mut findings, "AT-US-24", "Österreichische Datenschutzbehörde (DSB)",
            "US-Drittanbieter-Skripte (YouTube/reCAPTCHA/Meta/HubSpot) ohne Consent",
            "Art. 44 ff. DSGVO & § 165 TKG 2021", "CRÍTICO",
            "Einbindung von US-Diensten ohne vorgeschaltete Einwilligung (DSB-Spruchpraxis).",
            3000.0 * mult, 1200.0, 30000.0);
    }
    if site_reachable && (!osint.has_x_frame_options || !osint.has_referrer_policy) {
        push_f(&mut findings, "AT-SEC-25", "DSB / CERT.at",
            "Fehlende Schutzheader (X-Frame-Options / Referrer-Policy)",
            "Art. 32 Abs. 1 DSGVO (TOMs)", "MEDIO",
            "Weder X-Frame-Options noch Referrer-Policy sind vollständig gesetzt.",
            600.0 * mult, 300.0, 3000.0);
    }
    push_f(&mut findings, "AT-DSGVO-26", "Datenschutzbehörde (DSB)",
        "Löschkonzept & Speicherbegrenzung (Art. 17 DSGVO / BAO)",
        "Art. 5 Abs. 1 lit. e & Art. 17 DSGVO", "MEDIO",
        "Dokumentierte Löschfristen für Kunden-, Bewerber- und Buchhaltungsdaten.",
        1200.0 * mult, 500.0, 12000.0);
    push_f(&mut findings, "AT-WIEREG-27", "BMF (WiEReG-Registerbehörde)",
        "WiEReG-Meldung der wirtschaftlichen Eigentümer",
        "Wirtschaftliche Eigentümer Registergesetz (WiEReG)", "ALTO",
        "Jährliche Prüf- und Meldepflicht der wirtschaftlichen Eigentümer an das BMF (hohe Finanzstrafen).",
        2200.0 * mult, 1000.0, 100000.0);
    if employee_count >= 10 {
        push_f(&mut findings, "AT-ASCHG-28", "Arbeitsinspektorat / AUVA",
            "Präventivfachkräfte: Sicherheitsfachkraft (SFK) & Arbeitsmediziner",
            "§§ 73–79 ASchG", "ALTO",
            "Gesetzliche Pflicht zur präventiven Betreuung durch SFK und Arbeitsmediziner.",
            1900.0 * mult, 900.0, 16659.0);
        push_f(&mut findings, "AT-TELE-29", "Arbeitsinspektorat / DSB",
            "Telearbeitsgesetz-Vereinbarung & IT-Sicherheitsrichtlinie",
            "Telearbeitsgesetz (seit 2025) & Art. 32 DSGVO", "MEDIO",
            "Schriftliche Telearbeitsvereinbarung sowie technische Absicherung von Home-Office-Arbeitsplätzen.",
            1100.0 * mult, 500.0, 8000.0);
    }

    let min_fine_eur = round2(findings.iter().map(|f| f.min_fine_eur).sum());
    let total_estimated_fine_eur = round2(findings.iter().map(|f| f.estimated_fine_eur).sum());
    let max_fine_eur = round2(findings.iter().map(|f| f.max_fine_eur).sum());

    let mut weighted_pts: f64 = 0.0;
    for f in &findings {
        weighted_pts += match f.severity.as_str() {
            "CRÍTICO" => 9.0,
            "ALTO" => 4.5,
            "MEDIO" => 2.0,
            _ => 1.0,
        };
    }
    let emp_bonus = match employee_count {
        0..=9 => 0.0,
        10..=49 => 5.0,
        50..=249 => 10.0,
        _ => 14.0,
    };
    let curved = 22.0 + 73.0 * (1.0 - (-weighted_pts / 62.0).exp()) + emp_bonus * 0.4;
    let risk_score = (curved.round() as u32).clamp(22, 96);

    DachEvalSummary {
        jurisdiction: "AT".to_string(),
        currency: "EUR".to_string(),
        kmu_factor: mult,
        risk_score,
        min_fine_eur,
        total_estimated_fine_eur,
        max_fine_eur,
        findings,
    }
}
