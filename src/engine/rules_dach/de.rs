use crate::engine::osint_scanner::OsintResult;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DachFinding {
    pub code: String,
    pub agency: String,
    pub title: String,
    pub legal_basis: String,
    pub severity: String,
    pub description: String,
    pub estimated_fine_eur: f64,
    pub min_fine_eur: f64,
    pub max_fine_eur: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DachEvalSummary {
    pub jurisdiction: String,
    pub currency: String,
    pub kmu_factor: f64,
    pub risk_score: u32,
    pub min_fine_eur: f64,
    pub total_estimated_fine_eur: f64,
    pub max_fine_eur: f64,
    pub findings: Vec<DachFinding>,
}

pub fn is_valid_de_ust_id(raw: &str) -> bool {
    let s = raw.trim().to_uppercase();
    s.len() == 11 && s.starts_with("DE") && s[2..].chars().all(|c| c.is_ascii_digit())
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

pub fn evaluate_germany(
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
        push_f(&mut findings, "DE-WEB-00", "Technische OSINT-Prüfung",
            &format!("Website nicht erreichbar (HTTP {})", osint.http_status),
            "§ 5 DDG / Art. 13 DSGVO", "MEDIO",
            "Die angegebene Domain konnte nicht abgerufen werden. Web-Vektoren wurden nicht verifiziert.",
            0.0, 0.0, 0.0);
    } else if site_reachable {
        if !osint.has_impressum {
            push_f(&mut findings, "DE-DDG-01", "Landesmedienanstalten / Wettbewerbszentrale",
                "Fehlendes oder nicht verlinktes Impressum (§ 5 DDG)",
                "§ 5 Digitale-Dienste-Gesetz (DDG) / § 3a UWG", "CRÍTICO",
                "Kein direkter Impressum-Link im HTML erkannt. Hohes Abmahnrisiko und Bußgeld bis 50.000 EUR.",
                1800.0 * mult, 500.0, 50000.0);
        } else if !osint.impressum_reachable {
            push_f(&mut findings, "DE-DDG-01B", "Wettbewerbszentrale",
                "Impressum-Zielseite (/impressum) nicht direkt erreichbar",
                "§ 5 Abs. 1 DDG (leichte Erkennbarkeit & unmittelbare Erreichbarkeit)", "ALTO",
                "Impressum-Verweis im HTML vorhanden, aber direkter Aufruf von /impressum lieferte keinen HTTP-2xx-Status.",
                900.0 * mult, 300.0, 10000.0);
        }
        if !osint.has_privacy_policy {
            push_f(&mut findings, "DE-DSGVO-02", "Landesdatenschutzbeauftragte (DSK)",
                "Datenschutzerklärung fehlt oder nicht verlinkt",
                "Art. 13, 14 & 83 DSGVO", "CRÍTICO",
                "Kein erkennbarer Link zur Datenschutzerklärung auf der Startseite gefunden.",
                3500.0 * mult, 1500.0, 20000.0);
        }
        if !osint.has_ssl {
            push_f(&mut findings, "DE-DSGVO-03", "DSK / BSI",
                "Unzureichende Transportverschlüsselung (TLS)",
                "Art. 32 Abs. 1 DSGVO", if osint.has_form_inputs { "CRÍTICO" } else { "ALTO" },
                "Fehlende oder ungültige SSL/TLS-Verschlüsselung bei der Übertragung personenbezogener Daten.",
                2500.0 * mult, 1000.0, 15000.0);
        }
        if osint.has_trackers && !osint.has_cookie_banner {
            push_f(&mut findings, "DE-TDDDG-04", "BfDI / Landesdatenschutzbehörden",
                "Aktive Tracker ohne Consent-Management (Cookie-Banner)",
                "§ 25 TDDDG & Art. 6 DSGVO", "ALTO",
                "Tracking-Skripte erkannt, aber kein Consent-Management-System (CMP) im Skript-Tag nachgewiesen.",
                3000.0 * mult, 1000.0, 50000.0);
        }
        if osint.has_external_google_fonts {
            push_f(&mut findings, "DE-DSGVO-05", "Landesdatenschutzbeauftragte / Zivilgerichte",
                "Externe Google Fonts ohne lokales Hosting erkannt",
                "Art. 6 Abs. 1 DSGVO (LG München I, Az. 3 O 17493/20)", "ALTO",
                "Einbindung von fonts.googleapis.com / gstatic.com überträgt Besucher-IPs an US-Server.",
                1500.0 * mult, 500.0, 10000.0);
        }
        if !osint.has_hsts || !osint.has_csp {
            push_f(&mut findings, "DE-SEC-06", "BSI / DSK (TOMs)",
                "Fehlende HTTP-Sicherheitsheader (HSTS / CSP)",
                "Art. 32 Abs. 1 DSGVO (Stand der Technik / TOMs)", "MEDIO",
                "Strict-Transport-Security (HSTS) oder Content-Security-Policy (CSP) fehlen oder sind leer.",
                900.0 * mult, 400.0, 5000.0);
        }
    }

    // === PILAR 2: PRIVACIDAD & GOBIERNO DE DATOS ===
    push_f(&mut findings, "DE-DSGVO-07", "Landesdatenschutzbeauftragte (DSK)",
        "Verzeichnis von Verarbeitungstätigkeiten (VVT)",
        "Art. 30 DSGVO", "ALTO",
        "Nachweispflichtiges Verarbeitungsverzeichnis für Kunden-, Personal- und IT-Prozesse erforderlich.",
        2200.0 * mult, 1000.0, 20000.0);

    push_f(&mut findings, "DE-DSGVO-08", "Landesdatenschutzbeauftragte (DSK)",
        "Auftragsverarbeitungsverträge (AVV / DPA) mit IT-Dienstleistern",
        "Art. 28 DSGVO", "ALTO",
        "Fehlende oder veraltete AVV-Verträge mit Hosting-, Cloud-, CRM- und Lohnbuchhaltungsanbietern.",
        2000.0 * mult, 1000.0, 15000.0);

    push_f(&mut findings, "DE-DSGVO-09", "DSK / Aufsichtsbehörden",
        "Meldeprozess für Datenschutzverletzungen (72-Stunden-Frist)",
        "Art. 33 & 34 DSGVO", "MEDIO",
        "Dokumentierter Incident-Response-Prozess zur fristgerechten Meldung von Datenpannen binnen 72 Stunden.",
        1400.0 * mult, 500.0, 10000.0);

    if employee_count >= 20 {
        push_f(&mut findings, "DE-BDSG-10", "Landesdatenschutzbeauftragte",
            "Bestellung eines Datenschutzbeauftragten (DSB ab 20 Personen)",
            "§ 38 Abs. 1 BDSG & Art. 37 DSGVO", "CRÍTICO",
            "Ab 20 regelmäßig mit automatisierter Datenverarbeitung beschäftigten Personen ist ein DSB gesetzlich Pflicht.",
            4500.0 * mult, 2000.0, 50000.0);
    }

    // === PILAR 3: FISCAL & MERCANTIL ===
    if !is_valid_de_ust_id(tax_id) {
        push_f(&mut findings, "DE-USTG-11", "Finanzamt / BZSt",
            "USt-IdNr. nicht im Standardformat (DE + 9 Ziffern)",
            "§ 27a UStG / § 37a HGB", "MEDIO",
            "Für B2B-Rechnungen und das Impressum muss eine gültige deutsche USt-IdNr. vorliegen.",
            1000.0, 500.0, 5000.0);
    }

    push_f(&mut findings, "DE-GOBD-12", "Finanzamt (Betriebsprüfung)",
        "GoBD-Verfahrensdokumentation & revisionssichere Archivierung",
        "§§ 146, 147 AO & BMF-Schreiben GoBD", "ALTO",
        "Ohne aktuelle GoBD-Verfahrensdokumentation droht Hinzuschätzung bei der steuerlichen Betriebsprüfung.",
        3200.0 * mult, 1500.0, 25000.0);

    push_f(&mut findings, "DE-ERECH-13", "Finanzamt / BMF",
        "E-Rechnungspflicht im inländischen B2B-Geschäftsverkehr",
        "§ 14 Abs. 1 UStG (Wachstumschancengesetz, XRechnung / ZUGFeRD)", "MEDIO",
        "Verpflichtung zum Empfang und zur GoBD-konformen Archivierung strukturierter E-Rechnungen (EN 16931).",
        1200.0 * mult, 500.0, 5000.0);

    // === PILAR 4: LABORAL & SEGURIDAD ===
    if employee_count >= 1 {
        push_f(&mut findings, "DE-ARBSCHG-14", "Gewerbeaufsichtsamt / DGUV",
            "Dokumentierte Gefährdungsbeurteilung inkl. psychischer Belastungen",
            "§§ 5, 6 ArbSchG", "ALTO",
            "Ab dem ersten Beschäftigten gesetzlich vorgeschriebene Gefährdungsbeurteilung am Arbeitsplatz.",
            3000.0 * mult, 2500.0, 30000.0);

        push_f(&mut findings, "DE-ARBZG-15", "Gewerbeaufsichtsamt / Zoll",
            "Systematische Arbeitszeiterfassung (BAG-Beschluss / ArbZG)",
            "§ 3 Abs. 2 Nr. 1 ArbSchG & § 16 Abs. 2 ArbZG", "ALTO",
            "Objektives, verlässliches und zugängliches System zur Erfassung der täglichen Arbeitszeit erforderlich.",
            2200.0 * mult, 1000.0, 30000.0);

        push_f(&mut findings, "DE-AGG-16", "Antidiskriminierungsstelle / Arbeitsgerichte",
            "AGG-Schulungsnachweis & Beschwerdestelle",
            "§§ 12, 13 Allgemeines Gleichbehandlungsgesetz (AGG)", "MEDIO",
            "Nachweisbare Präventions- und Beschwerdestrukturen gegen Benachteiligung am Arbeitsplatz.",
            1100.0 * mult, 500.0, 10000.0);
    }

    if employee_count >= 50 {
        push_f(&mut findings, "DE-HINSCHG-17", "Bundesamt für Justiz (BfJ)",
            "Interne Meldestelle nach Hinweisgeberschutzgesetz (HinSchG)",
            "§ 12 Abs. 2 HinSchG", "CRÍTICO",
            "Unternehmen ab 50 Beschäftigten müssen verpflichtend eine interne Meldestelle für Hinweisgeber einrichten.",
            8000.0 * mult, 5000.0, 50000.0);
    }

    // === PILAR 5: DIGITAL & GOBERNANZA 2025-2026 ===
    if employee_count >= 10 {
        push_f(&mut findings, "DE-BFSG-18", "Marktüberwachungsstelle der Länder (MLBF)",
            "Digitale Barrierefreiheit (BFSG / WCAG 2.1 AA)",
            "Barrierefreiheitsstärkungsgesetz (BFSG, seit Juni 2025)", "ALTO",
            "Für digitale Dienste und E-Commerce ab 10 Beschäftigten verpflichtende Barrierefreiheitserklärung.",
            2600.0 * mult, 1000.0, 100000.0);
    }

    if employee_count >= 50 {
        push_f(&mut findings, "DE-NIS2-19", "BSI (Bundesamt für Sicherheit in der Informationstechnik)",
            "NIS2-Risikomanagement & Meldepflichten (BSIG)",
            "NIS2-Richtlinie (EU) 2022/2555 / BSIG", "CRÍTICO",
            "Cybersicherheits-Risikomanagement, Lieferkettensicherheit und Geschäftsleiterhaftung ab 50 Beschäftigten.",
            6500.0 * mult, 3000.0, 100000.0);
    }

    push_f(&mut findings, "DE-AIACT-20", "Bundesnetzagentur / EU AI Office",
        "KI-Kompetenzpflicht & KI-Nutzungsrichtlinie (EU AI Act)",
        "Art. 4 Verordnung (EU) 2024/1689 (EU AI Act)", "MEDIO",
        "Pflicht zur Sicherstellung ausreichender KI-Kompetenz bei Mitarbeitenden, die KI-Systeme im Betrieb nutzen.",
        1300.0 * mult, 500.0, 15000.0);

    // === PILAR 6: E-COMMERCE, TERCEROS EE.UU., PRIVACIDAD AVANZADA & CORPORATIVO ===
    if site_reachable && osint.is_ecommerce {
        if !osint.has_widerruf {
            push_f(&mut findings, "DE-EC-21", "Wettbewerbszentrale / Verbraucherzentrale",
                "Fehlende Widerrufsbelehrung im Online-Shop",
                "§ 312g & § 355 BGB / Art. 246a EGBGB", "CRÍTICO",
                "E-Commerce-Signale erkannt, aber kein direkter Link zur Widerrufsbelehrung vorhanden.",
                2400.0 * mult, 800.0, 25000.0);
        }
        if !osint.has_agb {
            push_f(&mut findings, "DE-EC-22", "Wettbewerbszentrale",
                "Fehlende oder nicht verlinkte AGB im Bestellprozess",
                "§§ 305 ff. BGB & § 312i BGB", "ALTO",
                "Keine klar verlinkten Allgemeinen Geschäftsbedingungen (AGB) auf der Shop-Startseite erkannt.",
                1400.0 * mult, 500.0, 15000.0);
        }
        push_f(&mut findings, "DE-EC-23", "Verbraucherzentrale / Zentrale Stelle Verpackungsregister",
            "VerpackG (LUCID-Registrierung) & Kündigungsbutton / PAngV",
            "§ 9 VerpackG, § 312k BGB & PAngV", "ALTO",
            "Online-Händler unterliegen der LUCID-Registrierungspflicht sowie strengen Preisangaben- und Kündigungsregeln.",
            2200.0 * mult, 1000.0, 100000.0);
    }
    if site_reachable && osint.has_us_third_party && !osint.has_cookie_banner {
        push_f(&mut findings, "DE-US-24", "Landesdatenschutzbeauftragte (DSK)",
            "US-Drittanbieter-Skripte (YouTube/reCAPTCHA/Meta/HubSpot) ohne Consent",
            "Art. 44 ff. DSGVO & § 25 TDDDG", "CRÍTICO",
            "Direkte Einbindung von US-Diensten ohne vorgeschaltete Einwilligung (DPF/SCC-Nachweis erforderlich).",
            3200.0 * mult, 1200.0, 30000.0);
    }
    if site_reachable && (!osint.has_x_frame_options || !osint.has_referrer_policy) {
        push_f(&mut findings, "DE-SEC-25", "BSI / DSK (TOMs)",
            "Fehlende Schutzheader (X-Frame-Options / Referrer-Policy)",
            "Art. 32 Abs. 1 DSGVO (Clickjacking- & Datenabfluss-Schutz)", "MEDIO",
            "Weder X-Frame-Options noch Referrer-Policy sind vollständig gesetzt.",
            650.0 * mult, 300.0, 3000.0);
    }
    push_f(&mut findings, "DE-DSGVO-26", "Landesdatenschutzbeauftragte (DSK)",
        "Löschkonzept & Aufbewahrungsfristen (DIN 66398 / Art. 17 DSGVO)",
        "Art. 5 Abs. 1 lit. e & Art. 17 DSGVO", "MEDIO",
        "Strukturiertes Löschkonzept zur Abgrenzung von DSGVO-Löschpflichten und steuerlichen Fristen (§ 147 AO).",
        1300.0 * mult, 500.0, 15000.0);
    push_f(&mut findings, "DE-GWG-27", "Bundesverwaltungsamt (BVA)",
        "Transparenzregister-Meldepflicht (Wirtschaftlich Berechtigte)",
        "§§ 18–20 Geldwäschegesetz (GwG)", "ALTO",
        "Seit Abschaffung der Mitteilungsfiktion müssen GmbH/UG/AG ihre wirtschaftlich Berechtigten aktiv melden.",
        2000.0 * mult, 1000.0, 100000.0);
    if employee_count >= 10 {
        push_f(&mut findings, "DE-ASIG-28", "Berufsgenossenschaft (DGUV V2)",
            "Betriebsärztliche & sicherheitstechnische Betreuung (ASiG / DGUV V2)",
            "ASiG & DGUV Vorschrift 2", "ALTO",
            "Verpflichtender Nachweis über Grund- und betriebsspezifische Betreuung durch Betriebsarzt und FaSi.",
            2100.0 * mult, 1000.0, 25000.0);
        push_f(&mut findings, "DE-BDSG-29", "Landesdatenschutzbeauftragte",
            "Beschäftigtendatenschutz & Home-Office-Sicherheitsrichtlinie",
            "§ 26 BDSG & Art. 32 DSGVO", "MEDIO",
            "Dokumentierte Regelungen für mobile Endgeräte, Home-Office und Personalaktenzugriffe.",
            1200.0 * mult, 500.0, 10000.0);
    }
    if employee_count >= 25 {
        push_f(&mut findings, "DE-DSFA-30", "Landesdatenschutzbeauftragte (DSK)",
            "Datenschutz-Folgenabschätzung (DSFA / DPIA) bei Risikoverarbeitungen",
            "Art. 35 DSGVO", "ALTO",
            "Erforderlich bei umfangreichem Profiling, Videoüberwachung oder systematischer Mitarbeiter-Auswertung.",
            2800.0 * mult, 1000.0, 30000.0);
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
        jurisdiction: "DE".to_string(),
        currency: "EUR".to_string(),
        kmu_factor: mult,
        risk_score,
        min_fine_eur,
        total_estimated_fine_eur,
        max_fine_eur,
        findings,
    }
}
