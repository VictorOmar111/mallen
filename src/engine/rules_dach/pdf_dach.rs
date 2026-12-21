use crate::engine::pdf_generator::{compile_typst_in_memory, sanitize_for_typst};

pub struct DachPdfFinding {
    pub code: String,
    pub title: String,
    pub legal_basis: String,
    pub agency: String,
    pub severity: String,
    pub fine_formatted: String,
}

fn format_dach_amount(val: f64, currency: &str) -> String {
    let fixed = format!("{:.2}", val.max(0.0));
    let mut parts = fixed.split('.');
    let int_part = parts.next().unwrap_or("0");
    let dec_part = parts.next().unwrap_or("00");
    let (thou_sep, dec_sep) = if currency == "CHF" { ("'", ".") } else { (".", ",") };
    let mut grouped = String::new();
    for (i, ch) in int_part.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            grouped.push_str(thou_sep);
        }
        grouped.push(ch);
    }
    let int_fmt: String = grouped.chars().rev().collect();
    format!("{}{}{} {}", int_fmt, dec_sep, dec_part, currency)
}

pub fn generate_dach_micro_pdf(
    jurisdiction: &str,
    tax_id: &str,
    company_name: Option<&str>,
    employees: u32,
    risk_score: u32,
    currency: &str,
    total_fine: f64,
    sha256_hash: &str,
    findings: &[DachPdfFinding],
) -> Result<Vec<u8>, String> {
    let country_name = match jurisdiction {
        "AT" => "Österreich (AT)",
        "CH" => "Schweiz / Suisse / Svizzera (CH)",
        _ => "Deutschland (DE)",
    };

    let safe_tax = sanitize_for_typst(tax_id);
    let company_prefix = company_name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| format!("{} — ", sanitize_for_typst(n)))
        .unwrap_or_default();
    let safe_country = sanitize_for_typst(country_name);
    let safe_curr = sanitize_for_typst(currency);
    let safe_hash = sanitize_for_typst(sha256_hash);
    let total_str = format_dach_amount(total_fine, &safe_curr);

    let mut rows = String::new();
    for f in findings {
        rows.push_str(&format!(
            "  [{}], [{} #linebreak() #text(size: 7.5pt, fill: rgb(\"#475569\"))[{} — {}]], [{}], [{}],\n",
            sanitize_for_typst(&f.code),
            sanitize_for_typst(&f.title),
            sanitize_for_typst(&f.legal_basis),
            sanitize_for_typst(&f.agency),
            sanitize_for_typst(&f.severity),
            sanitize_for_typst(&f.fine_formatted),
        ));
    }

    let typst_src = format!(
        r##"#set page(paper: "a4", margin: (x: 1.8cm, y: 1.8cm))
#set text(font: "DejaVu Sans", size: 9.5pt, fill: rgb("#0f172a"))

#rect(width: 100%, fill: rgb("#0f172a"), inset: 14pt, radius: 6pt)[
  #text(fill: rgb("#38bdf8"), size: 8pt, weight: "bold")[FIRMA PERICIAL MALLEN • DACH COMPLIANCE ENGINE]
  #linebreak()
  #text(fill: white, size: 15pt, weight: "bold")[Vorab-Gutachten 360° — {country}]
  #linebreak()
  #text(fill: rgb("#cbd5e1"), size: 8.5pt)[{company}Referenz / UID: {tax}  |  Mitarbeitende: {emp}  |  Risiko-Score: {score}/100]
]

#v(10pt)

#grid(
  columns: (1fr, 1fr),
  gutter: 10pt,
  rect(width: 100%, fill: rgb("#f8fafc"), stroke: 0.6pt + rgb("#cbd5e1"), inset: 10pt, radius: 4pt)[
    #text(size: 8pt, fill: rgb("#64748b"))[GESCHÄTZTES BUSSGELD-RISIKO]
    #linebreak()
    #text(size: 14pt, weight: "bold", fill: rgb("#b45309"))[{total}]
  ],
  rect(width: 100%, fill: rgb("#f8fafc"), stroke: 0.6pt + rgb("#cbd5e1"), inset: 10pt, radius: 4pt)[
    #text(size: 8pt, fill: rgb("#64748b"))[KRYPTOGRAFISCHES SSOT-SIEGEL (SHA-256)]
    #linebreak()
    #text(size: 7pt, font: "DejaVu Sans Mono", fill: rgb("#0f172a"))[{hash}]
  ]
)

#v(12pt)
#text(size: 11pt, weight: "bold")[Evaluierte Rechtsvektoren ({count} Befunde)]
#v(6pt)

#table(
  columns: (auto, 1fr, auto, auto),
  inset: 7pt,
  align: (left, left, center, right),
  fill: (_, row) => if row == 0 {{ rgb("#e2e8f0") }} else {{ white }},
  stroke: 0.5pt + rgb("#cbd5e1"),
  [*Code*], [*Befund & Rechtsgrundlage*], [*Stufe*], [*Exponat*],
{rows})

#v(14pt)
#rect(width: 100%, fill: rgb("#f1f5f9"), inset: 10pt, radius: 4pt)[
  #text(size: 8pt, fill: rgb("#334155"))[
    *Hinweis:* Dieses Vorab-Gutachten basiert auf deterministischer Regelprüfung und technischer OSINT-Telemetrie für {country}. Das vollständige 360°-Paket enthält 7 einsatzbereite Rechtsinstrumente sowie 10 SHA-256/Merkle-Zertifikate.
  ]
]
"##,
        country = safe_country,
        company = company_prefix,
        tax = safe_tax,
        emp = employees,
        score = risk_score,
        total = total_str,
        hash = safe_hash,
        count = findings.len(),
        rows = rows
    );

    compile_typst_in_memory(&typst_src)
}
