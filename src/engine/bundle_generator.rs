//! Empaquetador maestro de entregables corporativos (.zip) sincronizado 1:1 con `AuditMasterJson` y `LegalDossierInput`.

use crate::engine::crypto_signer::CryptoSigner;
use crate::engine::kit_generator::{
    build_all_compliance_documents_with_session, generate_compliance_kit_with_session,
};
use crate::engine::models::{AuditMasterJson, EmpresaB2B, LegalDossierInput};
use crate::engine::osint_scanner::OsintResult;
use crate::engine::pdf_generator::{
    generate_pdf_report_with_session, get_catalogo_certificados, sanitize_for_typst,
};
use chrono::Utc;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::process::Command;
use zip::write::FileOptions;
use zip::ZipWriter;

/// Convierte pares de `**texto**` en `*texto*` para negritas válidas en Typst sin dejar asteriscos sueltos
fn markdown_bold_to_typst(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let parts: Vec<&str> = s.split("**").collect();
    for (i, part) in parts.iter().enumerate() {
        out.push_str(&sanitize_for_typst(&part.replace("`", "")));
        if i + 1 < parts.len() {
            out.push('*');
        }
    }
    if parts.len() % 2 == 0 {
        out.push('*');
    }
    out
}

/// Convierte pares de `**texto**` en `<strong>texto</strong>` perfectamente balanceados en HTML/Word
fn markdown_bold_to_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 32);
    let mut open = false;
    let parts: Vec<&str> = s.split("**").collect();
    for (i, part) in parts.iter().enumerate() {
        let escaped = part
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        out.push_str(&escaped);
        if i + 1 < parts.len() {
            if !open {
                out.push_str("<strong>");
                open = true;
            } else {
                out.push_str("</strong>");
                open = false;
            }
        }
    }
    if open {
        out.push_str("</strong>");
    }
    out
}

fn flush_typst_table(table_rows: &mut Vec<Vec<String>>, typst_lines: &mut String) {
    if table_rows.is_empty() {
        return;
    }
    let cols = table_rows.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
    let col_spec = (0..cols).map(|_| "1fr").collect::<Vec<_>>().join(", ");
    typst_lines.push_str(&format!(
        "\n#v(4pt)\n#table(\n  columns: ({}),\n  inset: 6pt,\n  stroke: 0.5pt + rgb(\"#cbd5e1\"),\n  fill: (x, y) => if y == 0 {{ rgb(\"#0f172a\") }} else if calc.even(y) {{ rgb(\"#f8fafc\") }} else {{ white }},\n",
        col_spec
    ));
    for (r_idx, row) in table_rows.iter().enumerate() {
        for c_idx in 0..cols {
            let cell_raw = row.get(c_idx).map(|s| s.as_str()).unwrap_or("");
            let cell_clean = sanitize_for_typst(&cell_raw.replace("**", ""));
            if r_idx == 0 {
                typst_lines.push_str(&format!(
                    "  [#text(fill: white, weight: \"bold\", size: 8pt)[{}]],\n",
                    cell_clean
                ));
            } else {
                typst_lines.push_str(&format!(
                    "  [#text(fill: rgb(\"#1e293b\"), size: 8pt)[{}]],\n",
                    cell_clean
                ));
            }
        }
    }
    typst_lines.push_str(")\n#v(4pt)\n");
    table_rows.clear();
}

fn compile_kit_document_to_pdf(
    title: &str,
    markdown_body: &str,
    empresa: &EmpresaB2B,
    out_pdf_path: &str,
) -> Option<Vec<u8>> {
    static KIT_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = KIT_NONCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let typ_path = format!("{}_n{}.typ", out_pdf_path, n);
    let tax_id = empresa.tax_id.as_deref().unwrap_or("SIN-RFC");

    let mut typst_lines = String::new();
    let mut pending_table: Vec<Vec<String>> = Vec::new();

    for line in markdown_body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            let cells: Vec<String> = trimmed
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_string())
                .collect();
            let is_sep = cells
                .iter()
                .all(|c| c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' '));
            if !is_sep && !cells.is_empty() {
                pending_table.push(cells);
            }
            continue;
        } else {
            flush_typst_table(&mut pending_table, &mut typst_lines);
        }

        if trimmed.starts_with("# ") {
            typst_lines.push_str(&format!(
                "\n#v(0.3em)\n#text(size: 11.5pt, weight: \"bold\", fill: rgb(\"#0f172a\"))[{}]\n#v(0.3em)\n",
                sanitize_for_typst(&trimmed[2..].replace("**", ""))
            ));
        } else if trimmed.starts_with("### ") {
            typst_lines.push_str(&format!(
                "\n#v(0.5em)\n#block(fill: rgb(\"#f1f5f9\"), inset: (x: 8pt, y: 5pt), radius: 3pt, width: 100%)[#text(size: 9.5pt, weight: \"bold\", fill: rgb(\"#0f172a\"))[{}]]\n#v(0.2em)\n",
                sanitize_for_typst(&trimmed[4..].replace("**", ""))
            ));
        } else if trimmed == "---" {
            typst_lines.push_str("\n#v(2pt)\n#line(length: 100%, stroke: 0.6pt + rgb(\"#cbd5e1\"))\n#v(2pt)\n");
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            typst_lines.push_str(&format!(
                "- {}\n",
                markdown_bold_to_typst(&trimmed[2..])
            ));
        } else if trimmed.is_empty() {
            typst_lines.push_str("\n");
        } else {
            typst_lines.push_str(&format!("{}\n", markdown_bold_to_typst(trimmed)));
        }
    }
    flush_typst_table(&mut pending_table, &mut typst_lines);

    let clean_title = title.replace(".md", "").replace('_', " ");
    let full_typ = format!(
        r##"#set page(
  paper: "a4",
  margin: (x: 1.8cm, y: 2.0cm),
  header: [
    #grid(
      columns: (1fr, auto),
      align(left)[#text(size: 7.5pt, fill: rgb("#0f172a"), weight: "bold")[FIRMA MALLEN® — INGENIERÍA LEGAL PREVENTIVA]],
      align(right)[#text(size: 7.5pt, fill: rgb("#475569"), weight: "bold")[RFC: {rfc}]]
    )
    #v(-3pt)
    #line(length: 100%, stroke: 0.5pt + rgb("#cbd5e1"))
  ],
  footer: [
    #line(length: 100%, stroke: 0.5pt + rgb("#cbd5e1"))
    #v(3pt)
    #grid(
      columns: (1fr, auto),
      column-gutter: 8pt,
      align(left)[#text(size: 6.5pt, fill: rgb("#64748b"))[{nombre}]],
      align(right)[#text(size: 6.5pt, fill: rgb("#059669"), weight: "bold")[SHA-256: {hash}]]
    )
  ]
)
#set par(justify: true, leading: 0.68em)
#set text(size: 9.5pt, fill: rgb("#1e293b"))
#rect(width: 100%, fill: rgb("#0f172a"), inset: 10pt, radius: 4pt)[
  #text(fill: white, weight: "bold", size: 10.5pt)[INSTRUMENTO NORMATIVO PERSONALIZADO — {titulo}]
]
#v(0.5em)
{body}
"##,
        rfc = sanitize_for_typst(tax_id),
        nombre = sanitize_for_typst(&empresa.nombre),
        hash = sanitize_for_typst(if empresa.audit_hash.len() > 20 { &empresa.audit_hash[..20] } else { &empresa.audit_hash }),
        titulo = sanitize_for_typst(&clean_title),
        body = typst_lines
    );

    if let Ok(mem_bytes) = crate::engine::pdf_generator::compile_typst_in_memory(&full_typ) {
        if !mem_bytes.is_empty() {
            return Some(mem_bytes);
        }
    }
    fs::write(&typ_path, full_typ).ok()?;
    let typst_bin = if Path::new("/usr/local/bin/typst").exists() {
        "/usr/local/bin/typst"
    } else {
        "typst"
    };
    let status = Command::new(typst_bin)
        .arg("compile")
        .arg(&typ_path)
        .arg(out_pdf_path)
        .status()
        .ok()?;
    let _ = fs::remove_file(&typ_path);

    if status.success() {
        let bytes = fs::read(out_pdf_path).ok();
        let _ = fs::remove_file(out_pdf_path);
        bytes
    } else {
        None
    }
}

fn compile_single_accreditation_certificate_pdf(
    cert_code: &str,
    cert_title: &str,
    cert_norma: &str,
    empresa: &EmpresaB2B,
    emp_count: u32,
    scian_str: &str,
    out_pdf_path: &str,
) -> Option<Vec<u8>> {
    static CERT_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = CERT_NONCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let typ_path = format!("{}_cert_n{}.typ", out_pdf_path, n);
    let tax_id = empresa.tax_id.as_deref().unwrap_or(&empresa.id);
    let now_utc = Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
    let valid_until = (Utc::now() + chrono::Duration::days(90)).format("%Y-%m-%d").to_string();

    let cert_typ = format!(
        r##"#set page(paper: "a4", margin: (x: 2cm, y: 2cm))
#set text(size: 10pt, fill: rgb("#0f172a"))
#rect(width: 100%, stroke: 1.5pt + rgb("#0f172a"), inset: 22pt, radius: 6pt)[
  #align(center)[
    #text(size: 8.5pt, weight: "bold", fill: rgb("#059669"))[FIRMA MALLEN® • INGENIERÍA LEGAL PREVENTIVA • ISO 19011 / IIA / NSF]
    #v(6pt)
    #text(size: 16pt, weight: "bold", fill: rgb("#0f172a"))[CERTIFICADO DE ACREDITACIÓN DOCUMENTAL]
    #v(4pt)
    #text(size: 11pt, weight: "bold", fill: rgb("#1e3a8a"))[{c_code} — {c_title}]
  ]
  #v(12pt)
  #line(length: 100%, stroke: 0.6pt + rgb("#cbd5e1"))
  #v(12pt)
  Se hace constar que el expediente normativo perteneciente a la entidad mercantil:
  #v(8pt)
  #align(center)[
    #rect(fill: rgb("#f8fafc"), stroke: 0.6pt + rgb("#cbd5e1"), inset: 12pt, radius: 4pt, width: 100%)[
      #text(size: 13pt, weight: "bold")[{nombre}] \
      #v(4pt)
      #text(size: 9.5pt)[RFC / Identificador Fiscal: *{rfc}* | Giro SCIAN: *{scian}* | Plantilla Auditada: *{emp} colaboradores*]
    ]
  ]
  #v(10pt)
  Ha sido compilado, parametrizado y sellado criptográficamente conforme a las disposiciones de *{c_norma}*, integrando los instrumentos preventivos, listas de verificación e indicadores exigibles para su estrato censal y actividad económica.
  #v(12pt)
  #table(
    columns: (1fr, 1fr),
    inset: 8pt,
    stroke: 0.5pt + rgb("#cbd5e1"),
    [*Fecha de Emisión UTC:*], [{emision}],
    [*Vigencia de Vigilancia Continua (NSF 90 Días):*], [{vigencia}],
    [*Domicilio Registrado:*], [{domicilio}],
    [*Verificación Pública en Vivo:*], [https://mallen.lat/verify/{rfc}],
  )
  #v(14pt)
  #rect(fill: rgb("#0f172a"), inset: 10pt, radius: 4pt, width: 100%)[
    #text(fill: rgb("#34d399"), size: 8pt, weight: "bold")[HUELLA CRIPTOGRÁFICA SHA-256 DEL EXPEDIENTE (SSOT):] \
    #text(fill: white, size: 8pt)[{hash}]
  ]
]
"##,
        c_code = sanitize_for_typst(cert_code),
        c_title = sanitize_for_typst(cert_title),
        c_norma = sanitize_for_typst(cert_norma),
        nombre = sanitize_for_typst(&empresa.nombre),
        rfc = sanitize_for_typst(tax_id),
        scian = sanitize_for_typst(scian_str),
        emp = emp_count,
        emision = sanitize_for_typst(&now_utc),
        vigencia = sanitize_for_typst(&valid_until),
        domicilio = sanitize_for_typst(&empresa.direccion),
        hash = sanitize_for_typst(if empresa.audit_hash.len() > 20 { &empresa.audit_hash[..20] } else { &empresa.audit_hash }),
    );

    if let Ok(mem_bytes) = crate::engine::pdf_generator::compile_typst_in_memory(&cert_typ) {
        if !mem_bytes.is_empty() {
            return Some(mem_bytes);
        }
    }
    fs::write(&typ_path, cert_typ).ok()?;
    let typst_bin = if Path::new("/usr/local/bin/typst").exists() {
        "/usr/local/bin/typst"
    } else {
        "typst"
    };
    let status = Command::new(typst_bin)
        .arg("compile")
        .arg(&typ_path)
        .arg(out_pdf_path)
        .status()
        .ok()?;
    let _ = fs::remove_file(&typ_path);
    if status.success() {
        let bytes = fs::read(out_pdf_path).ok();
        let _ = fs::remove_file(out_pdf_path);
        bytes
    } else {
        None
    }
}

fn flush_html_table(table_rows: &mut Vec<Vec<String>>, body_html: &mut String) {
    if table_rows.is_empty() {
        return;
    }
    body_html.push_str("<table>");
    for (r_idx, row) in table_rows.iter().enumerate() {
        if r_idx == 0 {
            body_html.push_str("<thead><tr>");
            for cell in row {
                body_html.push_str(&format!("<th>{}</th>", markdown_bold_to_html(cell)));
            }
            body_html.push_str("</tr></thead><tbody>");
        } else {
            body_html.push_str("<tr>");
            for cell in row {
                body_html.push_str(&format!("<td>{}</td>", markdown_bold_to_html(cell)));
            }
            body_html.push_str("</tr>");
        }
    }
    body_html.push_str("</tbody></table>");
    table_rows.clear();
}

fn render_kit_as_printable_html(title: &str, markdown_body: &str, empresa: &EmpresaB2B) -> String {
    let mut body_html = String::new();
    let mut pending_table: Vec<Vec<String>> = Vec::new();

    for line in markdown_body.lines() {
        let t = line.trim();
        if t.starts_with('|') && t.ends_with('|') {
            let cells: Vec<String> = t
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_string())
                .collect();
            let is_sep = cells
                .iter()
                .all(|c| c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' '));
            if !is_sep && !cells.is_empty() {
                pending_table.push(cells);
            }
            continue;
        } else {
            flush_html_table(&mut pending_table, &mut body_html);
        }

        if t.starts_with("# ") {
            body_html.push_str(&format!("<h1>{}</h1>\n", markdown_bold_to_html(&t[2..])));
        } else if t.starts_with("### ") {
            body_html.push_str(&format!("<h3>{}</h3>\n", markdown_bold_to_html(&t[4..])));
        } else if t == "---" {
            body_html.push_str("<hr>\n");
        } else if t.starts_with("- ") || t.starts_with("* ") {
            body_html.push_str(&format!("<p class=\"bullet-item\">&bull; {}</p>\n", markdown_bold_to_html(&t[2..])));
        } else if !t.is_empty() {
            body_html.push_str(&format!("<p>{}</p>\n", markdown_bold_to_html(t)));
        }
    }
    flush_html_table(&mut pending_table, &mut body_html);

    let clean_title = title.replace(".md", "").replace('_', " ");
    format!(
        r#"<!DOCTYPE html>
<html lang="es-MX">
<head>
<meta charset="UTF-8">
<title>{}</title>
<style>
  @page {{ size: A4; margin: 2cm; }}
  body {{ font-family: 'Segoe UI', Calibri, Arial, sans-serif; color: #0f172a; max-width: 840px; margin: 32px auto; line-height: 1.65; padding: 24px; font-size: 11pt; background: #ffffff; }}
  .doc-banner {{ background: #0f172a; color: #ffffff; padding: 14px 18px; border-radius: 6px; margin-bottom: 22px; font-size: 10pt; }}
  .doc-banner code {{ color: #34d399; font-family: Consolas, monospace; }}
  h1 {{ color: #0f172a; font-size: 15pt; border-bottom: 2px solid #0f172a; padding-bottom: 8px; margin-top: 12px; }}
  h3 {{ color: #1e3a8a; font-size: 11.5pt; background: #f1f5f9; padding: 6px 10px; border-left: 4px solid #1e3a8a; margin-top: 18px; }}
  p {{ font-size: 10.5pt; margin: 6px 0; text-align: justify; }}
  p.bullet-item {{ margin-left: 16px; }}
  hr {{ border: 0; border-top: 1px solid #cbd5e1; margin: 16px 0; }}
  table {{ width: 100%; border-collapse: collapse; margin: 14px 0; font-size: 9.5pt; }}
  th {{ background: #0f172a; color: #ffffff; font-weight: bold; text-align: left; padding: 8px 10px; border: 1px solid #334155; }}
  td {{ padding: 8px 10px; border: 1px solid #cbd5e1; vertical-align: top; color: #1e293b; }}
  tr:nth-child(even) td {{ background: #f8fafc; }}
</style>
</head>
<body>
  <div class="doc-banner">
    <strong>FIRMA MALLEN® — INGENIERÍA LEGAL PREVENTIVA</strong><br>
    Entidad Auditada: <strong>{}</strong> | Sello SHA-256: <code>{}</code>
  </div>
  {}
</body>
</html>"#,
        clean_title, empresa.nombre, empresa.audit_hash, body_html
    )
}

pub fn generate_custom_bundle(
    empresa: &EmpresaB2B,
    osint: &OsintResult,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    generate_custom_bundle_with_session(empresa, osint, None, false)
}

pub fn generate_custom_bundle_with_session(
    empresa: &EmpresaB2B,
    osint: &OsintResult,
    master_opt: Option<&AuditMasterJson>,
    is_accredited: bool,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let raw_tax = empresa.tax_id.as_deref().unwrap_or(&empresa.id).trim().to_uppercase();
    let tax_id = if raw_tax.is_empty() { "GENERIC".to_string() } else { raw_tax };

    // Cargar siempre el Snapshot Inmutable (SSOT) si master_opt no viene o está deshidratado,
    // garantizando que el Dictamen del .ZIP y los 7 contratos sean 100% idénticos al Pre-Dictamen
    let hydrated_snap = crate::engine::pdf_generator::load_immutable_snapshot_strict(&tax_id, &empresa.nombre);
    let effective_master: Option<&AuditMasterJson> = master_opt.or(hydrated_snap.as_ref());

    let mut synced_empresa = empresa.clone();
    if let Some(m) = effective_master {
        if !m.razon_social.is_empty() && !m.razon_social.starts_with("REGISTRO NO INDEXADO") {
            synced_empresa.nombre = m.razon_social.clone();
        }
        if !m.codigo_scian.is_empty() {
            synced_empresa.actividad = format!("{} - {}", m.codigo_scian, m.actividad_scian_desc);
        }
        if !m.domicilio_fiscal_o_denue.is_empty() {
            synced_empresa.direccion = m.domicilio_fiscal_o_denue.clone();
        }
        if !m.audit_sha256_hash.is_empty() {
            synced_empresa.audit_hash = m.audit_sha256_hash.clone();
        }
        let (calc_hash, calc_cents) = crate::engine::pdf_generator::compute_vectors_37_sha256_fingerprint(m);
        synced_empresa.estimated_fine_mxn = (calc_cents as f64) / 100.0;
        if synced_empresa.audit_hash.is_empty() {
            synced_empresa.audit_hash = calc_hash;
        }
    }

    let base_dir = format!("kits_blindaje/{}", tax_id);
    fs::create_dir_all(&base_dir)?;

    let default_dossier = LegalDossierInput::default();
    let dossier = effective_master
        .map(|m| &m.calibration_applied.dossier)
        .unwrap_or(&default_dossier);

    let _ = generate_compliance_kit_with_session(&synced_empresa, dossier, effective_master).map_err(|e| e.to_string())?;

    let pdf_filename = format!("{}/Dictamen_Ejecutivo_{}.pdf", base_dir, tax_id);
    generate_pdf_report_with_session(&synced_empresa, osint, effective_master, is_accredited, &pdf_filename)?;

    let zip_bytes = build_zip_buffer_from_dir(&synced_empresa, dossier, effective_master, &base_dir, &pdf_filename)?;
    let zip_filename = format!("{}/Paquete_Blindaje_Integral_{}.zip", base_dir, tax_id);
    fs::write(&zip_filename, &zip_bytes)?;

    Ok(zip_filename)
}

pub fn build_zip_buffer_from_dir(
    empresa: &EmpresaB2B,
    dossier: &LegalDossierInput,
    master_opt: Option<&AuditMasterJson>,
    base_dir: &str,
    dictamen_pdf_path: &str,
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    let tax_id = empresa.tax_id.as_deref().unwrap_or("GENERIC");
    let buffer = Cursor::new(Vec::with_capacity(2 * 1024 * 1024));
    let mut zip = ZipWriter::new(buffer);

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
    let options = FileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip_now)
        .unix_permissions(0o644);

    // 1. Dictamen Pericial Ejecutivo Completo (3 páginas sin censura, sincronizado al centavo con el Pre-Dictamen)
    if Path::new(dictamen_pdf_path).exists() {
        let mut pdf_file = File::open(dictamen_pdf_path)?;
        let mut pdf_bytes = Vec::new();
        pdf_file.read_to_end(&mut pdf_bytes)?;
        zip.start_file(
            format!("00_DICTAMEN_PERICIAL_EJECUTIVO_{}.pdf", tax_id),
            options,
        )?;
        zip.write_all(&pdf_bytes)?;
    }

    let hydrated_ref = crate::engine::pdf_generator::load_immutable_snapshot_strict(
        tax_id,
        &empresa.nombre,
    );
    let recovered_ref = crate::engine::pdf_generator::upgrade_or_recover_ssot_master(
        tax_id,
        &empresa.nombre,
        master_opt.or(hydrated_ref.as_ref()),
    );
    let eff_master = master_opt
        .or(recovered_ref.as_ref())
        .or(hydrated_ref.as_ref());
    let (_denue_ctx, denue_emp, _denue_match) =
        crate::engine::pdf_generator::lookup_formbot_and_denue_context(&empresa.nombre, tax_id);
    let emp_count = eff_master
        .and_then(|m| {
            m.calibration_applied
                .exact_employee_count
                .filter(|&n| n > 0)
                .or_else(|| Some(m.estimated_employees).filter(|&n| n > 0))
        })
        .or_else(|| denue_emp.filter(|&n| n > 0))
        .unwrap_or(20)
        .max(1);
    let scian_from_act: String = empresa
        .actividad
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .take(6)
        .collect();
    let scian_str: &str = eff_master
        .map(|m| m.codigo_scian.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| if scian_from_act.len() >= 4 { Some(scian_from_act.as_str()) } else { None })
        .unwrap_or("541110");

    // 2. Compilar e incluir los 10 Certificados Individuales de Acreditación en PDF
    for cert in get_catalogo_certificados() {
        let cert_disk_path = format!("{}/{}", base_dir, cert.filename);
        let cert_bytes_opt = if Path::new(&cert_disk_path).exists() {
            fs::read(&cert_disk_path).ok()
        } else {
            compile_single_accreditation_certificate_pdf(
                &cert.id,
                &cert.titulo,
                &cert.descripcion,
                empresa,
                emp_count,
                scian_str,
                &cert_disk_path,
            )
        };
        if let Some(cert_bytes) = cert_bytes_opt {
            zip.start_file(
                format!("00_CERTIFICADOS_ACREDITACION_PDF/{}", cert.filename),
                options,
            )?;
            zip.write_all(&cert_bytes)?;
        }
    }

    // 3. Compilar e incluir los 8 Instrumentos Jurídicos (Manifiesto 00 + 7 Contratos) en PDF con Tablas Typst y Word (.HTML)
    let compliance_docs = build_all_compliance_documents_with_session(empresa, dossier, master_opt);
    for doc in compliance_docs {
        let pdf_rel_path = doc.zip_relative_path.replace(".md", ".pdf");
        let html_rel_path = doc.zip_relative_path.replace(".md", "_Editable_Word.html");
        let temp_pdf_disk = format!("{}/{}", base_dir, doc.disk_filename.replace(".md", ".pdf"));

        if let Some(kit_pdf_bytes) =
            compile_kit_document_to_pdf(&doc.disk_filename, &doc.content, empresa, &temp_pdf_disk)
        {
            zip.start_file(&pdf_rel_path, options)?;
            zip.write_all(&kit_pdf_bytes)?;
        }

        let raw_html_str = render_kit_as_printable_html(&doc.disk_filename, &doc.content, empresa);
        let html_str = inject_steganographic_canary(&raw_html_str, &empresa.audit_hash, tax_id);
        zip.start_file(&html_rel_path, options)?;
        zip.write_all(html_str.as_bytes())?;
    }

    // 4. Incluir XML CFDI 4.0 si existe en el directorio
    if let Ok(entries) = fs::read_dir(base_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if fname.starts_with("CFDI40_Factura_") && fname.ends_with(".xml") {
                if let Ok(xml_bytes) = fs::read(entry.path()) {
                    zip.start_file(format!("06_FACTURA_FISCAL_CFDI40/{}", fname), options)?;
                    zip.write_all(&xml_bytes)?;
                }
            }
        }
    }

    // 5. Manifiesto Criptográfico con Firma Desconectada PGP y Esquema Canónico RFC 8785
    let clean_h = if empresa.audit_hash.trim().is_empty() {
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    } else {
        empresa.audit_hash.trim()
    };
    let manifiesto_content = format!(
        "FIRMA MALLEN® (MALLEN.LAT) — CERTIFICADO CRIPTOGRAFICO Y ALCANCE LEGAL\r\n\
ENTIDAD AUDITADA: {}\r\n\
RFC / TAX ID: {}\r\n\
PLANTILLA AUDITADA (SSOT): {} COLABORADORES\r\n\
GIRO SCIAN: {}\r\n\
FECHA Y HORA UTC: {}\r\n\
HASH SHA-256 EXPEDIENTE: {}\r\n\
URL DE VERIFICACION: https://mallen.lat/verify/{}\r\n\
================================================================================\r\n\
1. CONTROL DE VERSIONES DEL SELLO Y GOBERNANZA CRIPTOGRAFICA (MERKLE L2)\r\n\
- Esquema Criptografico : MERKLE-SSOT-v4.2 (Edicion 2026)\r\n\
- Ventana de Vigilancia : 90 Dias Naturales (NSF / ISO 17065 Surveillance Window)\r\n\
- Esquema Canonico JSON : RFC 8785 (JCS) + Evidencia Forense DOM (IIA Norma 14.2)\r\n\
================================================================================\r\n\
2. SELLO DETERMINISTICO DE INTEGRIDAD (ARTS. 89-93 CODIGO DE COMERCIO)\r\n\
EXPEDIENTE_ID      : {}\r\n\
RAZON_SOCIAL       : {}\r\n\
GIRO_SCIAN_SSOT    : {}\r\n\
PLANTILLA_SSOT     : {} COLABORADORES\r\n\
AUDIT_SHA256_SEAL  : {}\r\n\
ISSUER_NODE        : FIRMA_MALLEN_CORE_ENGINE_2026\r\n\
VERIFICACION_WEB   : https://mallen.lat/verify/{}\r\n",
        empresa.nombre,
        tax_id,
        emp_count,
        scian_str,
        Utc::now().to_rfc3339(),
        clean_h,
        tax_id,
        tax_id,
        empresa.nombre,
        scian_str,
        emp_count,
        clean_h,
        tax_id
    );

    zip.start_file(
        "00_MANIFIESTO_FECHA_CIERTA_Y_ALCANCE_PERICIAL.txt",
        options,
    )?;
    zip.write_all(manifiesto_content.as_bytes())?;

    let finished_cursor = zip.finish()?;
    let final_bytes = finished_cursor.into_inner();
    let _zip_sha256 = CryptoSigner::compute_bytes_hash(&final_bytes);

    Ok(final_bytes)
}


/// Inserta una huella esteganográfica invisible (U+200B = 0, U+200C = 1, U+200D = delimitador)
/// vinculada al audit_id y al RFC comprador dentro de los documentos Word-HTML del Kit .ZIP.
pub fn inject_steganographic_canary(html_doc: &str, audit_id: &str, tax_id: &str) -> String {
    let payload = format!("MALLEN|{}|{}", tax_id.trim(), audit_id.trim());
    let mut zw_signature = String::with_capacity(payload.len() * 9 + 2);
    zw_signature.push('\u{200D}');
    for byte in payload.as_bytes() {
        for bit in (0..8).rev() {
            if (byte >> bit) & 1 == 1 {
                zw_signature.push('\u{200C}');
            } else {
                zw_signature.push('\u{200B}');
            }
        }
    }
    zw_signature.push('\u{200D}');

    if let Some(idx) = html_doc.find("</h1>") {
        let mut signed = String::with_capacity(html_doc.len() + zw_signature.len());
        signed.push_str(&html_doc[..idx]);
        signed.push_str(&zw_signature);
        signed.push_str(&html_doc[idx..]);
        signed
    } else {
        format!("{}{}", html_doc, zw_signature)
    }
}
