use crate::engine::osint_scanner::OsintResult;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ChFinding {
    pub code: String,
    pub agency: String,
    pub title: String,
    pub legal_basis: String,
    pub severity: String,
    pub description: String,
    pub estimated_fine_chf: f64,
    pub min_fine_chf: f64,
    pub max_fine_chf: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChEvalSummary {
    pub jurisdiction: String,
    pub currency: String,
    pub kmu_factor: f64,
    pub risk_score: u32,
    pub min_fine_chf: f64,
    pub total_estimated_fine_chf: f64,
    pub max_fine_chf: f64,
    pub findings: Vec<ChFinding>,
}

pub fn is_valid_ch_uid(raw: &str) -> bool {
    let cleaned: String = raw
        .trim()
        .to_uppercase()
        .replace("MWST", "")
        .replace("TVA", "")
        .replace("IVA", "")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    cleaned.len() == 12
        && cleaned.starts_with("CHE")
        && cleaned[3..].chars().all(|c| c.is_ascii_digit())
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
    list: &mut Vec<ChFinding>,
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
    list.push(ChFinding {
        code: code.to_string(),
        agency: agency.to_string(),
        title: title.to_string(),
        legal_basis: legal_basis.to_string(),
        severity: severity.to_string(),
        description: description.to_string(),
        estimated_fine_chf: round2(est),
        min_fine_chf: round2(min),
        max_fine_chf: round2(max),
    });
}

pub fn evaluate_switzerland(
    tax_id: &str,
    osint: &OsintResult,
    employee_count: u32,
) -> ChEvalSummary {
    let mut findings = Vec::new();
    let mult = kmu_multiplier(employee_count);
    let has_domain = osint.domain_found.is_some();
    let site_reachable = has_domain && osint.http_status >= 200 && osint.http_status < 400;

    // === PILAR 1: WEB & OSINT TÉCNICO ===
    if has_domain && !site_reachable {
        push_f(&mut findings, "CH-WEB-00", "Technische OSINT-Prüfung (CH)",
            &format!("Website nicht erreichbar (HTTP {})", osint.http_status),
            "Art. 3 Abs. 1 lit. s UWG / Art. 19 nDSG", "MEDIO",
            "Die angegebene Domain konnte nicht abgerufen werden. Web-Vektoren wurden nicht verifiziert.",
            0.0, 0.0, 0.0);
    } else if site_reachable {
        if !osint.has_impressum {
            push_f(&mut findings, "CH-UWG-01", "SECO / Zivilgerichte",
                "Fehlendes Impressum im elektronischen Geschäftsverkehr (Art. 3 UWG)",
                "Art. 3 Abs. 1 lit. s UWG", "CRÍTICO",
                "Kein direkter Impressum-Link im HTML erkannt. Zivil- und strafrechtliche Haftung bei Verstoss.",
                2000.0 * mult, 500.0, 25000.0);
        } else if !osint.impressum_reachable {
            push_f(&mut findings, "CH-UWG-01B", "SECO",
                "Impressum-Zielseite (/impressum) nicht direkt erreichbar",
                "Art. 3 Abs. 1 lit. s UWG", "ALTO",
                "Impressum-Verweis im HTML vorhanden, aber direkter Aufruf von /impressum lieferte keinen HTTP-2xx-Status.",
                950.0 * mult, 300.0, 10000.0);
        }
        if !osint.has_privacy_policy {
            push_f(&mut findings, "CH-NDSG-02", "EDÖB / IFPDT (Schweiz)",
                "Datenschutzerklärung fehlt (Art. 19 nDSG — Persönliche Busse)",
                "Art. 19, 60–63 nDSG", "CRÍTICO",
                "Das Schweizer nDSG sanktioniert verantwortliche Führungspersonen persönlich bis CHF 250'000.",
                6000.0 * mult, 2500.0, 250000.0);
        }
        if !osint.has_ssl {
            push_f(&mut findings, "CH-NDSG-03", "EDÖB / NCSC",
                "Unzureichende Datensicherheit / TLS-Verschlüsselung (Art. 8 nDSG)",
                "Art. 8 nDSG & Art. 1–5 DSV", if osint.has_form_inputs { "CRÍTICO" } else { "ALTO" },
                "Fehlende oder ungültige SSL/TLS-Verschlüsselung bei der Übertragung von Personendaten.",
                3500.0 * mult, 1500.0, 250000.0);
        }
        if osint.has_trackers && !osint.has_cookie_banner {
            push_f(&mut findings, "CH-FMG-04", "BAKOM / EDÖB",
                "Aktive Tracker ohne transparente Cookie-Steuerung (Art. 45c FMG)",
                "Art. 45c FMG & Art. 6 nDSG", "ALTO",
                "Tracking-Skripte erkannt, aber kein Consent-Management-System (CMP) im Skript-Tag nachgewiesen.",
                2500.0 * mult, 1000.0, 50000.0);
        }
        if osint.has_external_google_fonts {
            push_f(&mut findings, "CH-NDSG-05", "EDÖB / IFPDT (Schweiz)",
                "Externe Google Fonts (Datenbekanntgabe ins Ausland, Art. 16 nDSG)",
                "Art. 16 & Art. 19 nDSG", "ALTO",
                "Externe Einbindung von Google Fonts überträgt IP-Daten ins Ausland ohne lokale Auslieferung.",
                1800.0 * mult, 500.0, 15000.0);
        }
        if !osint.has_hsts || !osint.has_csp {
            push_f(&mut findings, "CH-SEC-06", "EDÖB / NCSC",
                "Fehlende HTTP-Sicherheitsheader (HSTS / CSP — Art. 8 nDSG)",
                "Art. 8 nDSG & Art. 1–5 DSV", "MEDIO",
                "Strict-Transport-Security (HSTS) oder Content-Security-Policy (CSP) fehlen oder sind leer.",
                1000.0 * mult, 500.0, 10000.0);
        }
    }

    // === PILAR 2: PRIVACIDAD & DATOS (nDSG) ===
    push_f(&mut findings, "CH-NDSG-07", "EDÖB / IFPDT",
        "Verzeichnis der Bearbeitungstätigkeiten (Art. 12 nDSG)",
        "Art. 12 nDSG & Art. 24 DSV", "ALTO",
        "Strukturierte Dokumentation der Datenbearbeitungen und Auslandsbekanntgaben (Art. 16 nDSG).",
        2600.0 * mult, 1000.0, 50000.0);

    push_f(&mut findings, "CH-NDSG-08", "EDÖB / IFPDT",
        "Auftragsbearbeitungsverträge (ADV) mit Cloud- & IT-Partnern",
        "Art. 9 nDSG & Art. 61 lit. b nDSG", "CRÍTICO",
        "Vorsätzliche Missachtung der Anforderungen an die Auftragsbearbeitung ist persönlich strafbar (bis CHF 250'000).",
        3800.0 * mult, 1500.0, 250000.0);

    push_f(&mut findings, "CH-NDSG-09", "EDÖB / NCSC",
        "Meldeprozess für Verletzungen der Datensicherheit (Art. 24 nDSG)",
        "Art. 24 nDSG", "MEDIO",
        "Rasche Meldung schwerwiegender Datensicherheitsverletzungen an den EDÖB erforderlich.",
        1600.0 * mult, 500.0, 20000.0);

    // === PILAR 3: FISCAL & MERCANTIL ===
    if !is_valid_ch_uid(tax_id) {
        push_f(&mut findings, "CH-UID-10", "Zefix / ESTV (BFS)",
            "Schweizer UID-Nummer nicht im Standardformat (CHE-xxx.xxx.xxx)",
            "UIDG / Art. 954a OR", "MEDIO",
            "Für MWST-Rechnungen und Handelsregister-Angaben muss eine gültige UID-Nummer vorliegen.",
            1000.0, 500.0, 5000.0);
    }

    push_f(&mut findings, "CH-GEBUEV-11", "ESTV / Revisionsstelle",
        "Revisionssichere 10-Jahres-Archivierung nach GeBüV",
        "Art. 957 & 958f OR / GeBüV", "ALTO",
        "Geschäftsbücher, Buchungsbelege und Geschäftsberichte müssen 10 Jahre unveränderbar archiviert werden.",
        3200.0 * mult, 1500.0, 25000.0);

    if employee_count >= 10 {
        push_f(&mut findings, "CH-OR-12", "Handelsregisteramt / Revisionsstelle",
            "Verzeichnis der wirtschaftlich Berechtigten (Art. 697j / 790a OR)",
            "Art. 697j / 790a OR", "ALTO",
            "Obligatorische Führung des Verzeichnisses wirtschaftlich berechtigter Personen für AG/GmbH.",
            3500.0 * mult, 1500.0, 10000.0);
    }

    // === PILAR 4: LABORAL & SEGURIDAD ===
    if employee_count >= 1 {
        push_f(&mut findings, "CH-ARBG-13", "SECO / SUVA / EKAS",
            "Arbeitssicherheit & Gesundheitsschutz nach EKAS-Richtlinie 6508",
            "Art. 6 ArG & Art. 11a VUV (EKAS 6508)", "ALTO",
            "Pflicht zur systematischen Gefährdungsermittlung und Prävention gegenüber SUVA/SECO ab dem 1. Mitarbeitenden.",
            3000.0 * mult, 1500.0, 30000.0);

        push_f(&mut findings, "CH-ARG-14", "Kantonales Arbeitsinspektorat",
            "Arbeitszeiterfassung & Dokumentationspflicht (Art. 46 ArG)",
            "Art. 46 ArG & Art. 73 ArGV 1", "ALTO",
            "Pflicht zur systematischen Erfassung von Arbeitszeit, Pausen und Überzeit für kantonale Kontrollen.",
            2400.0 * mult, 1000.0, 20000.0);

        push_f(&mut findings, "CH-GLG-15", "EBG / Zivilgerichte",
            "Schutz vor Diskriminierung & Lohngleichheits-Compliance",
            "Gleichstellungsgesetz (GlG)", "MEDIO",
            "Präventionspflicht am Arbeitsplatz (und Lohngleichheitsanalyse ab 100 Mitarbeitenden).",
            1400.0 * mult, 500.0, 15000.0);
    }

    // === PILAR 5: DIGITAL & GOBERNANZA 2025-2026 ===
    if employee_count >= 50 {
        push_f(&mut findings, "CH-ISG-16", "BACS (Bundesamt für Cybersicherheit)",
            "Cyber-Meldepflicht & Informationssicherheits-Governance (ISG)",
            "Informationssicherheitsgesetz (ISG, seit April 2025)", "ALTO",
            "Erhöhte Melde- und Sicherheitsanforderungen für kritische Dienstleister und KMU-Lieferketten.",
            4500.0 * mult, 2000.0, 50000.0);
    }

    push_f(&mut findings, "CH-AI-17", "EDÖB / BAKOM",
        "Transparenz bei automatisierten Einzelentscheidungen & KI-Einsatz",
        "Art. 21 nDSG (Automatisierte Einzelentscheidung)", "MEDIO",
        "Informationspflicht gegenüber betroffenen Personen bei automatisierten oder KI-gestützten Entscheidungen.",
        1500.0 * mult, 500.0, 20000.0);

    // === PILAR 6: E-COMMERCE, TERCEROS EE.UU., PRIVACIDAD AVANZADA & CORPORATIVO ===
    if site_reachable && osint.is_ecommerce {
        if !osint.has_agb {
            push_f(&mut findings, "CH-EC-21", "SECO / Zivilgerichte",
                "Fehlende AGB & Preisbekanntgabe im Online-Shop (PBV / UWG)",
                "Art. 3 Abs. 1 lit. s UWG & Preisbekanntgabeverordnung (PBV)", "ALTO",
                "E-Commerce-Signale erkannt, aber keine klar verlinkten AGB / Kaufbedingungen gefunden.",
                1800.0 * mult, 600.0, 20000.0);
        }
        push_f(&mut findings, "CH-EC-22", "SECO",
            "Bestellprozess-Transparenz & Korrekturmöglichkeit (Art. 3 UWG)",
            "Art. 3 Abs. 1 lit. s Ziff. 2–4 UWG", "MEDIO",
            "Pflicht zur klaren Darstellung der Bestellschritte, Korrekturmöglichkeit und sofortigen Bestätigung.",
                1200.0 * mult, 500.0, 15000.0);
    }
    if site_reachable && osint.has_us_third_party && !osint.has_cookie_banner {
        push_f(&mut findings, "CH-US-23", "EDÖB / IFPDT (Schweiz)",
            "US-Drittanbieter-Skripte (YouTube/reCAPTCHA/Meta/HubSpot) — Art. 16 nDSG",
            "Art. 16 & Art. 19 nDSG (Datenbekanntgabe ins Ausland)", "CRÍTICO",
            "Direkte Übermittlung von Personendaten an US-Dienste ohne transparente Information und Rechtsgrundlage.",
            3400.0 * mult, 1500.0, 250000.0);
    }
    if site_reachable && (!osint.has_x_frame_options || !osint.has_referrer_policy) {
        push_f(&mut findings, "CH-SEC-24", "EDÖB / NCSC",
            "Fehlende Schutzheader (X-Frame-Options / Referrer-Policy — Art. 8 nDSG)",
            "Art. 8 nDSG & Art. 1–5 DSV", "MEDIO",
            "Weder X-Frame-Options noch Referrer-Policy sind vollständig gesetzt.",
            750.0 * mult, 300.0, 5000.0);
    }
    push_f(&mut findings, "CH-NDSG-25", "EDÖB / IFPDT",
        "Lösch- & Vernichtungskonzept für Personendaten (Art. 6 Abs. 4 nDSG)",
        "Art. 6 Abs. 4 nDSG & Art. 958f OR", "MEDIO",
        "Personendaten müssen vernichtet oder anonymisiert werden, sobald der Bearbeitungszweck entfällt.",
        1500.0 * mult, 500.0, 20000.0);
    if employee_count >= 10 {
        push_f(&mut findings, "CH-ASA-26", "SUVA / EKAS",
            "Beizug von Spezialisten der Arbeitssicherheit (ASA / EKAS 6508)",
            "Art. 11a–11g VUV (EKAS-Richtlinie 6508)", "ALTO",
            "Pflicht zur nachweisbaren Einbindung einer Branchenlösung oder ASA-Spezialisten bei erhöhten Risiken.",
            2400.0 * mult, 1000.0, 25000.0);
        push_f(&mut findings, "CH-OR-27", "EDÖB / Arbeitsgerichte",
            "Mitarbeiterdatenschutz & Home-Office-Reglement (Art. 328b OR)",
            "Art. 328b OR & Art. 8 nDSG", "MEDIO",
            "Klare Regelung für private/geschäftliche Nutzung von IT-Mitteln und Schutz von Personaldaten.",
            1400.0 * mult, 500.0, 15000.0);
    }
    if employee_count >= 25 {
        push_f(&mut findings, "CH-DSFA-28", "EDÖB / IFPDT",
            "Datenschutz-Folgenabschätzung (DSFA — Art. 22 nDSG)",
            "Art. 22 & Art. 23 nDSG", "ALTO",
            "Obligatorische DSFA vor Einführung neuer Technologien oder umfangreicher Bearbeitung besonders schützenswerter Daten.",
            3000.0 * mult, 1200.0, 50000.0);
    }

    let min_fine_chf = round2(findings.iter().map(|f| f.min_fine_chf).sum());
    let total_estimated_fine_chf = round2(findings.iter().map(|f| f.estimated_fine_chf).sum());
    let max_fine_chf = round2(findings.iter().map(|f| f.max_fine_chf).sum());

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

    ChEvalSummary {
        jurisdiction: "CH".to_string(),
        currency: "CHF".to_string(),
        kmu_factor: mult,
        risk_score,
        min_fine_chf,
        total_estimated_fine_chf,
        max_fine_chf,
        findings,
    }
}
