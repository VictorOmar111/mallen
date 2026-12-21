use chrono::Utc;
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static DACH_DOC_NONCE: AtomicU64 = AtomicU64::new(1);

fn esc_typst(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('#', "\\#")
        .replace('$', "\\$")
        .replace('*', "\\*")
        .replace('_', "\\_")
        .replace('<', "\\<")
        .replace('>', "\\>")
        .replace('@', "\\@")
        .replace('`', "\\`")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn strip_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

/// Reemplaza cada `<span class="fill">...</span>` buscando el `</span>` inmediatamente posterior.
fn replace_fill_spans(input: &str) -> String {
    let mut out = input.to_string();
    let open = "<span class=\"fill\">";
    let close = "</span>";
    let mut cursor = 0;
    while let Some(rel_s) = out[cursor..].find(open) {
        let s = cursor + rel_s;
        if let Some(rel_e) = out[s + open.len()..].find(close) {
            let e = s + open.len() + rel_e + close.len();
            out.replace_range(s..e, "────────────────────────────");
            cursor = s + "────────────────────────────".len();
        } else {
            break;
        }
    }
    out
}

fn flush_table(rows: &mut Vec<Vec<String>>, out: &mut String) {
    if rows.is_empty() {
        return;
    }
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
    out.push_str(&format!(
        "\n#table(\n  columns: ({}),\n  inset: 6pt,\n  stroke: 0.5pt + rgb(\"#cbd5e1\"),\n  fill: (_, y) => if y == 0 {{ rgb(\"#f1f5f9\") }} else {{ white }},\n",
        vec!["1fr"; cols].join(", ")
    ));
    for (r_idx, row) in rows.iter().enumerate() {
        for c_idx in 0..cols {
            let cell = row.get(c_idx).map(|s| s.as_str()).unwrap_or("");
            if r_idx == 0 {
                out.push_str(&format!("  [*{}*],\n", esc_typst(cell)));
            } else {
                out.push_str(&format!("  [{}],\n", esc_typst(cell)));
            }
        }
    }
    out.push_str(")\n#v(6pt)\n");
    rows.clear();
}

/// Convierte el HTML estructurado de un instrumento DACH en bloques Typst reales (títulos, listas y `#table`).
fn html_to_typst_blocks(html: &str) -> String {
    let body = if let (Some(a), Some(b)) = (html.find("<body"), html.rfind("</body>")) {
        if let Some(gt) = html[a..].find('>') {
            &html[a + gt + 1..b]
        } else {
            html
        }
    } else {
        html
    };

    let cleaned = replace_fill_spans(body)
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<tr>", "\n@@TR@@")
        .replace("</tr>", "\n")
        .replace("</th>", "@@CELL@@")
        .replace("</td>", "@@CELL@@")
        .replace("<h1>", "\n@@H1@@")
        .replace("</h1>", "\n")
        .replace("<h2>", "\n@@H2@@")
        .replace("</h2>", "\n")
        .replace("<h3>", "\n@@H3@@")
        .replace("</h3>", "\n")
        .replace("<li>", "\n@@LI@@")
        .replace("</li>", "\n")
        .replace("</p>", "\n")
        .replace("</div>", "\n");

    let plain = strip_tags(&cleaned);
    let mut out = String::new();
    let mut pending_table: Vec<Vec<String>> = Vec::new();

    for raw_line in plain.lines() {
        let ln = raw_line.trim();
        if ln.is_empty() || ln.starts_with("Firma Pericial Mallen •") {
            continue;
        }
        if let Some(row_str) = ln.strip_prefix("@@TR@@") {
            let cells: Vec<String> = row_str
                .split("@@CELL@@")
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect();
            if !cells.is_empty() {
                pending_table.push(cells);
            }
            continue;
        }

        flush_table(&mut pending_table, &mut out);

        if let Some(h) = ln.strip_prefix("@@H1@@") {
            let t = h.trim();
            if !t.is_empty() {
                out.push_str(&format!(
                    "\n#text(size: 13pt, weight: \"bold\", fill: rgb(\"#0f172a\"))[{}]\n#v(4pt)\n",
                    esc_typst(t)
                ));
            }
        } else if let Some(h) = ln.strip_prefix("@@H2@@") {
            let t = h.trim();
            if !t.is_empty() {
                out.push_str(&format!(
                    "\n#v(6pt)\n#block(width: 100%, below: 4pt, stroke: (bottom: 0.6pt + rgb(\"#cbd5e1\")), inset: (bottom: 3pt))[#text(size: 10.5pt, weight: \"bold\", fill: rgb(\"#0f172a\"))[{}]]\n",
                    esc_typst(t)
                ));
            }
        } else if let Some(h) = ln.strip_prefix("@@H3@@") {
            let t = h.trim();
            if !t.is_empty() {
                out.push_str(&format!(
                    "\n#text(size: 9.8pt, weight: \"bold\", fill: rgb(\"#1e293b\"))[{}]\n#v(2pt)\n",
                    esc_typst(t)
                ));
            }
        } else if let Some(li) = ln.strip_prefix("@@LI@@") {
            let t = li.trim();
            if !t.is_empty() {
                out.push_str(&format!("- {}\n", esc_typst(t)));
            }
        } else {
            out.push_str(&format!("{}\n\n", esc_typst(ln)));
        }
    }
    flush_table(&mut pending_table, &mut out);
    out
}

pub fn compile_dach_html_to_typst_pdf(
    jurisdiction: &str,
    lang: &str,
    tax_id: &str,
    company_name: Option<&str>,
    doc_filename: &str,
    html_bytes: &[u8],
    audit_hash: &str,
) -> Option<Vec<u8>> {
    let n = DACH_DOC_NONCE.fetch_add(1, Ordering::SeqCst);
    let typ_path = format!("/tmp/mallen_dach_doc_{}_{}.typ", std::process::id(), n);
    let pdf_path = format!("/tmp/mallen_dach_doc_{}_{}.pdf", std::process::id(), n);

    let html_str = String::from_utf8_lossy(html_bytes);
    let body_typst = html_to_typst_blocks(&html_str);
    let ts = Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
    let entity = company_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("────────────────────────────");

    let (hdr_label, sig_left, sig_right, ftr_label) = if jurisdiction == "CH" && lang.starts_with("fr") {
        (
            "FIRMA PERICIAL MALLEN — INSTRUMENT JURIDIQUE CERTIFIÉ (CH / fr-CH)",
            "Lieu, date et signature de la direction",
            "Responsable conformité / Délégué nLPD",
            "Vérification cryptographique SHA-256",
        )
    } else if jurisdiction == "CH" && lang.starts_with("it") {
        (
            "FIRMA PERICIAL MALLEN — STRUMENTO GIURIDICO CERTIFICATO (CH / it-CH)",
            "Luogo, data e firma della direzione",
            "Responsabile conformità / Consulente nLPD",
            "Verifica crittografica SHA-256",
        )
    } else {
        (
            "FIRMA PERICIAL MALLEN — ZERTIFIZIERTES RECHTSINSTRUMENT (DACH)",
            "Ort, Datum und rechtsverbindliche Unterschrift (Geschäftsführung)",
            "Compliance- / Datenschutzverantwortlicher",
            "Kryptografische SHA-256 Integritätsprüfung",
        )
    };

    let typst_src = format!(
        r##"#set page(
  paper: "a4",
  margin: (top: 2.2cm, bottom: 2.0cm, left: 2.0cm, right: 2.0cm),
  header: [
    #set text(size: 7.5pt, fill: rgb("#475569"))
    #grid(
      columns: (1fr, auto),
      [{hdr}],
      [{jur} | UID: {tax}]
    )
    #line(length: 100%, stroke: 0.5pt + rgb("#cbd5e1"))
  ],
  footer: [
    #line(length: 100%, stroke: 0.5pt + rgb("#cbd5e1"))
    #set text(size: 7.2pt, fill: rgb("#64748b"))
    #grid(
      columns: (1fr, auto),
      [{ftr}: {hash_short}... | {ts}],
      [Seite #context counter(page).display("1 / 1", both: true)]
    )
  ]
)
#set text(font: ("Liberation Sans", "DejaVu Sans", "Arial"), size: 9.2pt, fill: rgb("#0f172a"), hyphenate: false)
#set par(leading: 0.65em, justify: true)

#block(
  width: 100%,
  fill: rgb("#f8fafc"),
  stroke: (left: 3pt + rgb("#0f172a"), rest: 0.5pt + rgb("#e2e8f0")),
  inset: 10pt,
  radius: 2pt,
)[
  #text(size: 8pt, weight: "bold", fill: rgb("#475569"))[{doc_name}] \
  #text(size: 9pt)[*Entität / Unternehmen:* {entity} #h(12pt) *UID / Steuernummer:* {tax} #h(12pt) *Jurisdiktion:* {jur}]
]
#v(6pt)

{body}

#v(16pt)
#block(breakable: false, width: 100%)[
  #line(length: 100%, stroke: 0.6pt + rgb("#94a3b8"))
  #v(14pt)
  #grid(
    columns: (1fr, 1fr),
    gutter: 24pt,
    [
      #line(length: 90%, stroke: 0.6pt + rgb("#0f172a"))
      #v(2pt)
      #text(size: 8pt, fill: rgb("#334155"))[{sig_l}]
    ],
    [
      #line(length: 90%, stroke: 0.6pt + rgb("#0f172a"))
      #v(2pt)
      #text(size: 8pt, fill: rgb("#334155"))[{sig_r}]
    ]
  )
]
"##,
        hdr = esc_typst(hdr_label),
        jur = esc_typst(jurisdiction),
        tax = esc_typst(tax_id),
        ftr = esc_typst(ftr_label),
        hash_short = &audit_hash[..audit_hash.len().min(20)],
        ts = esc_typst(&ts),
        doc_name = esc_typst(doc_filename),
        entity = esc_typst(entity),
        body = body_typst,
        sig_l = esc_typst(sig_left),
        sig_r = esc_typst(sig_right),
    );

    if let Err(e) = fs::write(&typ_path, typst_src) {
        eprintln!("[DACH Typst] Error escribiendo {}: {}", typ_path, e);
        return None;
    }

    let result = match Command::new("typst").args(["compile", &typ_path, &pdf_path]).output() {
        Ok(out) if out.status.success() => fs::read(&pdf_path).ok(),
        Ok(out) => {
            eprintln!(
                "[DACH Typst] Fallo compilando {}: {}",
                doc_filename,
                String::from_utf8_lossy(&out.stderr)
            );
            None
        }
        Err(e) => {
            eprintln!("[DACH Typst] No se pudo ejecutar typst para {}: {}", doc_filename, e);
            None
        }
    };

    let _ = fs::remove_file(&typ_path);
    let _ = fs::remove_file(&pdf_path);
    result
}
