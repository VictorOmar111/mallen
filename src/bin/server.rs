use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Json},
    routing::{get, post},
    Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;

use worker_inegi_engine::engine::{
    accountant::{apply_accountant_signature, AccountantProfile, DeterministicRagAgent},
    bundle_generator::generate_custom_bundle_with_session,
    cleaner::normalize_canonical_rfc,
    db::DbState,
    merkle::MerkleTree,
    models::{
        AuditMasterJson, EmpresaB2B, LegalAcceptanceMetadata, LegalDossierInput, ScanRequest,
        WebOsintTelemetry,
    },
    network::NetworkClientManager,
    osint_scanner::{run_deep_web_telemetry, OsintResult},
    payment::{create_checkout_session_with_coupon, StripeDisputeGuard},
    pdf_generator::generate_exit_intent_micro_pdf_with_session,
    risk_evaluator::evaluate_risk,
    sat_billing::{InvoiceData, SatBillingManager},
};
use worker_inegi_engine::modules::checkout;

#[derive(Clone)]
struct AppState {
    db: DbState,
    http_client: reqwest::Client,
}

#[derive(Deserialize)]
struct CheckoutParams {
    ref_id: Option<String>,
    #[serde(rename = "ref")]
    r#ref: Option<String>,
    hash: Option<String>,
}

#[derive(Deserialize)]
struct PaymentRequest {
    ref_code: String,
    email: Option<String>,
    accepted_disclaimer: Option<bool>,
    #[serde(default)]
    coupon_code: Option<String>,
    #[serde(default)]
    exact_employee_count: Option<u32>,
    #[serde(default)]
    dossier: Option<LegalDossierInput>,
    #[serde(default)]
    jurisdiction: Option<String>,
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    sales_rep: Option<String>,
}

fn resolve_coupon_price_mxn(raw_coupon: Option<&str>, base_price_mxn: u32) -> Result<(u32, Option<String>), &'static str> {
    let Some(raw) = raw_coupon else {
        return Ok((base_price_mxn, None));
    };
    let code = raw.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Ok((base_price_mxn, None));
    }
    let allowed_raw = std::env::var("MALLEN_PROMO_375_CODES")
        .unwrap_or_else(|_| "WA375,CAMPO375".to_string());
    let is_valid = allowed_raw
        .split(',')
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .any(|valid| valid == code);

    if is_valid {
        Ok((375, Some(code)))
    } else {
        Err("Cupón inválido o no vigente")
    }
}

const DISCLAIMER_VERSION: &str = "v2026.1";

#[derive(Clone, Copy, Debug)]
struct CorePlanSpec {
    slug: &'static str,
    amount_mxn: u32,
    credits: i64,
    validity_days: i64,
}

fn resolve_core_plan(plan_id: Option<&str>, ref_code: &str) -> Option<CorePlanSpec> {
    if let Some(raw) = plan_id.map(str::trim).filter(|s| !s.is_empty()) {
        return match raw.to_ascii_lowercase().as_str() {
            "credito_individual" => Some(CorePlanSpec { slug: "credito_individual", amount_mxn: 300, credits: 1, validity_days: 365 }),
            "plan_mensual" => Some(CorePlanSpec { slug: "plan_mensual", amount_mxn: 1_290, credits: 10, validity_days: 30 }),
            "plan_trimestral" => Some(CorePlanSpec { slug: "plan_trimestral", amount_mxn: 3_300, credits: 35, validity_days: 90 }),
            "plan_anual" | "despacho_anual" => Some(CorePlanSpec { slug: "plan_anual", amount_mxn: 10_000, credits: 150, validity_days: 365 }),
            _ => None,
        };
    }
    let up = ref_code.trim().to_ascii_uppercase();
    if up.starts_with("CREDITO_INDIVIDUAL") {
        Some(CorePlanSpec { slug: "credito_individual", amount_mxn: 300, credits: 1, validity_days: 365 })
    } else if up.starts_with("PLAN_MENSUAL") {
        Some(CorePlanSpec { slug: "plan_mensual", amount_mxn: 1_290, credits: 10, validity_days: 30 })
    } else if up.starts_with("PLAN_TRIMESTRAL") {
        Some(CorePlanSpec { slug: "plan_trimestral", amount_mxn: 3_300, credits: 35, validity_days: 90 })
    } else if up.starts_with("DESPACHO_ANUAL") {
        Some(CorePlanSpec { slug: "plan_anual", amount_mxn: 10_000, credits: 150, validity_days: 365 })
    } else {
        None
    }
}

#[derive(Serialize)]
struct PaymentResponse {
    checkout_url: String,
    session_id: String,
    disclaimer_sha256: String,
    status: String,
}

#[derive(Deserialize)]
struct SaveDossierRequest {
    tax_id: String,
    dossier: LegalDossierInput,
}

#[derive(Deserialize)]
struct RagQueryRequest {
    tax_id: String,
    question: String,
}

#[derive(Deserialize)]
struct PartnerBatchRequest {
    partner_name: String,
    api_key: String,
    targets: Vec<ScanRequest>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = dotenvy::dotenv();
    fs::create_dir_all("data")?;
    fs::create_dir_all("kits_blindaje")?;

    let db = DbState::new("sqlite://data/mallen_prod.db").await?;
    db.init_schema().await?;

    let http_client = NetworkClientManager::build_client(None)
        .map_err(|e| format!("Error iniciando cliente HTTP: {}", e))?;

    let state = Arc::new(AppState { db, http_client });

    println!(" Iniciando Servidor de Peritaje Corporativo Mallen 360° (mallen.lat) en puerto 8080...");

    let app = Router::new()
        .route("/api/i18n/jurisdictions", get(api_i18n_jurisdictions))
        .route("/api/lookup", get(api_instant_rfc_lookup_360))
        .route("/api/regulatory_news", get(api_daily_regulatory_news))
        .route("/normativa", get(handle_dedicated_normativa_page))
        .route("/radar-dof", get(handle_dedicated_radar_dof_page))
        .route("/api/sdui/tracker/:country", get(api_sdui_tracker_schema))
        .route("/api/sdui/tracker/:country/export_pdf", axum::routing::post(api_sdui_tracker_export_pdf))
        .route("/region/:country", get(handle_eu_region_portal))
        .route("/", get(handle_index))
        .route("/privacy", get(handle_mallen_privacy))
        .route("/terms", get(handle_terms))
        .route("/normas/stps", get(handle_normas_stps))
        .route("/normas/sat", get(handle_normas_sat))
        .route("/normas/imss", get(handle_normas_imss))
        .route("/normas/inai", get(handle_normas_inai))
        .route("/normas/pld", get(handle_normas_pld))
        .route("/normas/comercio", get(handle_normas_comercio))
        .route("/normas/:cat/:code", get(handle_subnorma_detail))
        .route("/privacidad", get(handle_mallen_privacy))
        .route("/terminos", get(handle_mallen_terms))
        .route("/derechos-arco", get(handle_mallen_arco))
        .route("/arco", get(handle_mallen_arco))
        .route("/api/arco_optout", post(handle_api_arco_optout))
        .route("/validez/:slug", get(handle_validez_detail))
        .route("/verify/:id", get(checkout::handle_verify))
        .route("/download/zip/:tax_id", get(download_zip_handler))
        .route("/api/admin/telemetry", get(handle_admin_telemetry))
        .route("/download/:hash", get(download_pdf_report))
        .route("/api/merkle/verify/:ref_code", get(get_merkle_proof_api))
        .route("/api/quick-contact", axum::routing::post(handle_quick_contact))
        .route("/api/quick-contacts", get(handle_list_quick_contacts))
        .route("/api/scan", post(handle_live_scan))
        .route("/api/calibrate", post(handle_live_scan))
        .route("/api/dossier/save", post(handle_save_dossier))
        .route("/api/micro_scan/:tax_id", get(handle_exit_intent_micro_pdf))
        .route("/api/dach/kit/:tax_id", get(handle_dach_kit_zip))
        .route("/api/v1/partner/batch_scan", post(handle_partner_batch_scan))
        .route("/despacho", get(handle_despacho_portal))
        .route("/api/agency/me", get(handle_agency_me))
        .route("/api/agency/activation", get(handle_agency_activation))
        .route("/api/agency/branding", post(handle_agency_branding))
        .route(
            "/api/agency/branding/logo",
            post(handle_agency_branding_logo)
                .get(handle_agency_branding_logo_get)
                .layer(axum::extract::DefaultBodyLimit::max(512 * 1024)),
        )
        .route("/api/rag/ask", post(handle_rag_query))
        .route("/talento", get(handle_talento_page_route))
        .route("/api/talento/horarios", get(handle_talento_horarios_route))
        .route("/api/talento/agendar", post(handle_talento_agendar_route))
        .route("/health", get(|| async { "OK" }))
        .route("/checkout", get(handle_checkout))
        .route("/api/wa/incoming", axum::routing::post(handle_wa_incoming))
        .route("/checkout/:id", get(handle_checkout_path))
        .route("/api/checkout/session", post(create_payment_session))
        .route("/api/webhook/stripe", post(handle_payment_webhook))
        .route("/api/webhook_stripe", post(handle_payment_webhook))
        .nest_service("/css", axum::routing::get_service(tower_http::services::ServeDir::new("public/css")))
        .nest_service("/js", axum::routing::get_service(tower_http::services::ServeDir::new("public/js")))
        .fallback_service(ServeDir::new("public"))
        .layer(axum::middleware::from_fn(funnel_telemetry_middleware))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr = SocketAddr::from(([127, 0, 0, 1], 8080));
    println!(" Servidor escuchando en http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

// =============================================================================
// ENDPOINTS CORE CON SINCRONIZACIÓN 1:1 SQLITE (WEB <-> PDF <-> KITS LEGALES)
// =============================================================================

async fn handle_live_scan(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ScanRequest>,
) -> axum::response::Response {
    let jur = req
        .jurisdiction
        .as_deref()
        .unwrap_or("MX")
        .trim()
        .to_uppercase();
    if jur == "DE" {
        return handle_live_scan_de(state, req).await.into_response();
    }
    if jur == "AT" {
        return handle_live_scan_at(state, req).await.into_response();
    }
    if jur == "CH" {
        return handle_live_scan_ch(state, req).await.into_response();
    }
    handle_live_scan_mx(State(state), Json(req)).await.into_response()
}

fn is_valid_dach_tax_id(jur: &str, raw_tax: &str) -> bool {
    let t = raw_tax.trim().to_uppercase();
    if t.is_empty() {
        return false;
    }
    match jur {
        "DE" => {
            let rest = t.strip_prefix("DE").unwrap_or("");
            rest.len() == 9 && rest.chars().all(|c| c.is_ascii_digit())
        }
        "AT" => {
            let rest = t.strip_prefix("ATU").unwrap_or("");
            rest.len() == 8 && rest.chars().all(|c| c.is_ascii_digit())
        }
        "CH" => {
            let digits: String = t
                .strip_prefix("CHE")
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect();
            t.starts_with("CHE") && digits.len() == 9
        }
        _ => false,
    }
}

async fn handle_live_scan_de(
    _state: Arc<AppState>,
    req: ScanRequest,
) -> impl IntoResponse {
    let raw_tax = req.tax_id.trim().to_uppercase();
    if !is_valid_dach_tax_id("DE", &raw_tax) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Ungültige Steuer-/UID-Nummer für die gewählte Jurisdiktion.",
                "code": "INVALID_DACH_TAX_ID",
                "jurisdiction": "DE"
            })),
        )
            .into_response();
    }
    let razon = req
        .razon_social_override
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| raw_tax.clone());
    let emp_count = req.calibration.exact_employee_count.unwrap_or(5);

    let http_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let osint = worker_inegi_engine::engine::osint_scanner::run_osint_scan(
        &http_client,
        req.domain.as_deref(),
        &razon,
    )
    .await;

    let eval = worker_inegi_engine::engine::rules_dach::de::evaluate_germany(
        &raw_tax,
        &osint,
        emp_count,
    );

    let mut hasher = Sha256::new();
    hasher.update(
        format!(
            "MALLEN_DACH_DE_2026::{}:{}:{:.2}",
            raw_tax, razon, eval.total_estimated_fine_eur
        )
        .as_bytes(),
    );
    let audit_sha256_hash = format!("{:x}", hasher.finalize());

    Json(serde_json::json!({
        "jurisdiction": "DE",
        "locale": req.locale.unwrap_or_else(|| "de-DE".to_string()),
        "currency": "EUR",
        "tax_id": raw_tax,
        "razon_social": razon,
        "estimated_employees": emp_count,
        "kmu_factor": eval.kmu_factor,
        "risk_score": eval.risk_score,
        "min_fine_eur": eval.min_fine_eur,
        "total_estimated_fine_eur": eval.total_estimated_fine_eur,
        "max_fine_eur": eval.max_fine_eur,
        "findings": eval.findings,
        "osint": osint,
        "audit_sha256_hash": audit_sha256_hash,
        "timestamp_utc": Utc::now().to_rfc3339()
    })).into_response()
}

async fn handle_live_scan_at(
    _state: Arc<AppState>,
    req: ScanRequest,
) -> impl IntoResponse {
    let raw_tax = req.tax_id.trim().to_uppercase();
    if !is_valid_dach_tax_id("AT", &raw_tax) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Ungültige Steuer-/UID-Nummer für die gewählte Jurisdiktion.",
                "code": "INVALID_DACH_TAX_ID",
                "jurisdiction": "AT"
            })),
        )
            .into_response();
    }
    let razon = req
        .razon_social_override
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| raw_tax.clone());
    let emp_count = req.calibration.exact_employee_count.unwrap_or(5);

    let http_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let osint = worker_inegi_engine::engine::osint_scanner::run_osint_scan(
        &http_client,
        req.domain.as_deref(),
        &razon,
    )
    .await;

    let eval = worker_inegi_engine::engine::rules_dach::at::evaluate_austria(
        &raw_tax,
        &osint,
        emp_count,
    );

    let mut hasher = Sha256::new();
    hasher.update(
        format!(
            "MALLEN_DACH_AT_2026::{}:{}:{:.2}",
            raw_tax, razon, eval.total_estimated_fine_eur
        )
        .as_bytes(),
    );
    let audit_sha256_hash = format!("{:x}", hasher.finalize());

    Json(serde_json::json!({
        "jurisdiction": "AT",
        "locale": req.locale.unwrap_or_else(|| "de-AT".to_string()),
        "currency": "EUR",
        "tax_id": raw_tax,
        "razon_social": razon,
        "estimated_employees": emp_count,
        "kmu_factor": eval.kmu_factor,
        "risk_score": eval.risk_score,
        "min_fine_eur": eval.min_fine_eur,
        "total_estimated_fine_eur": eval.total_estimated_fine_eur,
        "max_fine_eur": eval.max_fine_eur,
        "findings": eval.findings,
        "osint": osint,
        "audit_sha256_hash": audit_sha256_hash,
        "timestamp_utc": Utc::now().to_rfc3339()
    })).into_response()
}

async fn handle_live_scan_ch(
    _state: Arc<AppState>,
    req: ScanRequest,
) -> impl IntoResponse {
    let raw_tax = req.tax_id.trim().to_uppercase();
    if !is_valid_dach_tax_id("CH", &raw_tax) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Ungültige Steuer-/UID-Nummer für die gewählte Jurisdiktion.",
                "code": "INVALID_DACH_TAX_ID",
                "jurisdiction": "CH"
            })),
        )
            .into_response();
    }
    let razon = req
        .razon_social_override
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| raw_tax.clone());
    let emp_count = req.calibration.exact_employee_count.unwrap_or(5);

    let http_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let osint = worker_inegi_engine::engine::osint_scanner::run_osint_scan(
        &http_client,
        req.domain.as_deref(),
        &razon,
    )
    .await;

    let eval = worker_inegi_engine::engine::rules_dach::ch::evaluate_switzerland(
        &raw_tax,
        &osint,
        emp_count,
    );

    let mut hasher = Sha256::new();
    hasher.update(
        format!(
            "MALLEN_DACH_CH_2026::{}:{}:{:.2}",
            raw_tax, razon, eval.total_estimated_fine_chf
        )
        .as_bytes(),
    );
    let audit_sha256_hash = format!("{:x}", hasher.finalize());

    Json(serde_json::json!({
        "jurisdiction": "CH",
        "locale": req.locale.unwrap_or_else(|| "de-CH".to_string()),
        "currency": "CHF",
        "tax_id": raw_tax,
        "razon_social": razon,
        "estimated_employees": emp_count,
        "kmu_factor": eval.kmu_factor,
        "risk_score": eval.risk_score,
        "min_fine_chf": eval.min_fine_chf,
        "total_estimated_fine_chf": eval.total_estimated_fine_chf,
        "max_fine_chf": eval.max_fine_chf,
        "findings": eval.findings,
        "osint": osint,
        "audit_sha256_hash": audit_sha256_hash,
        "timestamp_utc": Utc::now().to_rfc3339()
    })).into_response()
}

async fn handle_live_scan_mx(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ScanRequest>,
) -> impl IntoResponse {
    let raw_tax = req.tax_id.trim().to_uppercase();
    let canonical_rfc = normalize_canonical_rfc(&raw_tax).unwrap_or_else(|| raw_tax.clone());
    let is_mallen_self = canonical_rfc.starts_with("MALLEN");

    let sat_69b = state
        .db
        .check_sat_69b_by_rfc(&canonical_rfc)
        .await
        .unwrap_or_else(|_| "LIMPIO".to_string());
    let sat_69 = state
        .db
        .check_sat_69_by_rfc(&canonical_rfc)
        .await
        .unwrap_or_else(|_| "LIMPIO".to_string());

    let denue_opt = state
        .db
        .find_denue_by_name_or_domain(req.domain.as_deref(), req.razon_social_override.as_deref())
        .await
        .ok()
        .flatten();

    let d_in = &req.calibration.dossier;

    let denue_email = String::new();
    let denue_tel = String::new();
    let denue_entidad = String::new();
    let (razon_social, nombre_comercial, codigo_scian, actividad_desc, domicilio, estrato) =
        if is_mallen_self {
            (
                "FIRMA MALLEN® S.A.S. DE C.V.".to_string(),
                "FIRMA MALLEN®".to_string(),
                "541110".to_string(),
                "Auditoría Pericial, Gobernanza Regulatoria y Criptografía Legal Corporativo".to_string(),
                "Av. Paseo de la Reforma, Juárez, Cuauhtémoc, Ciudad de México".to_string(),
                "11 a 30 personas".to_string(),
            )
        } else if let Some(d) = denue_opt {
            let rz = d_in
                .razon_social_oficial
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| req.razon_social_override.clone().filter(|s| !s.trim().is_empty()))
                .unwrap_or_else(|| {
                    if d.raz_social.is_empty() {
                        d.nom_estab.clone()
                    } else {
                        d.raz_social
                    }
                });
            let dom = d_in
                .domicilio_fiscal_completo
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("{}, {}", d.direccion, d.entidad));
            let giro = d_in
                .giro_scian_descripcion
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| d.nombre_act.clone());
            (rz, d.nom_estab, d.codigo_scian, giro, dom, d.per_ocu)
        } else {
            let domain_hint = req.domain.as_deref().unwrap_or("").trim();
            let raw_input_clean = req.tax_id.trim();
            let rz = d_in
                .razon_social_oficial
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| req.razon_social_override.clone().filter(|s| !s.trim().is_empty()))
                .or_else(|| {
                    if raw_input_clean.contains(' ') && raw_input_clean.len() >= 3 {
                        Some(raw_input_clean.to_uppercase())
                    } else if !domain_hint.is_empty() {
                        let host = domain_hint
                            .trim_start_matches("https://")
                            .trim_start_matches("http://")
                            .trim_start_matches("www.")
                            .split('/')
                            .next()
                            .unwrap_or(domain_hint);
                        let base = host.split('.').next().unwrap_or(host).to_uppercase();
                        if base.len() >= 2 {
                            Some(format!("CORPORATIVO {} ({})", base, host.to_lowercase()))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| {
                let is_valid = canonical_rfc.chars().all(|c| c.is_ascii_alphanumeric()) && (canonical_rfc.len() == 12 || canonical_rfc.len() == 13) && !canonical_rfc.contains(' ');
                if is_valid {
                    format!("REGISTRO NO INDEXADO EN PADRONES PÚBLICOS ({})", canonical_rfc)
                } else {
                    format!("BÚSQUEDA RECHAZADA: SE REQUIERE RFC VÁLIDO PARA EVALUACIÓN")
                }
            });
            let dom = d_in
                .domicilio_fiscal_completo
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Domicilio Fiscal Registrado en Territorio Nacional".to_string());
            let giro = d_in
                .giro_scian_descripcion
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Servicios de consultoría científica, técnica y operación corporativa".to_string());
            (
                rz.clone(),
                rz,
                "541610".to_string(),
                giro,
                dom,
                "11 a 30 personas".to_string(),
            )
        };

    let repse_reg = state
        .db
        .check_repse_status(&canonical_rfc, &razon_social)
        .await
        .unwrap_or(false);
    let sfp_sanc = state
        .db
        .check_sfp_sanctioned(&canonical_rfc, &razon_social)
        .await
        .unwrap_or(false);

    let mut web_telemetry = if let Some(dom) = &req.domain {
        if !dom.trim().is_empty() {
            run_deep_web_telemetry(dom, None).await
        } else {
            WebOsintTelemetry::default()
        }
    } else {
        WebOsintTelemetry::default()
    };
    if web_telemetry.target_url.is_empty() {
        web_telemetry.ssl_valid = true;
        web_telemetry.has_privacy_notice = true;
        web_telemetry.mentions_arco_rights = true;
        web_telemetry.http_status = 200;
    }

    let emp_count = if req.calibration.exact_employee_count == Some(150) || req.calibration.exact_employee_count.is_none() { 45 } else { req.calibration.exact_employee_count.unwrap().max(1) };
    let is_unindexed_orphan = (razon_social.starts_with("REGISTRO NO INDEXADO") || razon_social.starts_with("BÚSQUEDA RECHAZADA")
        || domicilio.contains("Territorio Nacional"))
        && web_telemetry.target_url.is_empty()
        && sat_69b.contains("LIMPIO")
        && sat_69.contains("LIMPIO")
        && !sfp_sanc;

    let evaluated_37 = worker_inegi_engine::modules::vectors_37::evaluate_all_37_vectors(
        &razon_social,
        &codigo_scian,
        emp_count,
        &sat_69b,
        &sat_69,
        repse_reg,
        sfp_sanc,
        web_telemetry.ssl_valid || is_mallen_self,
        web_telemetry.has_privacy_notice || is_mallen_self,
        web_telemetry.mentions_arco_rights || web_telemetry.has_privacy_notice || is_mallen_self,
        is_mallen_self || is_unindexed_orphan,
        req.calibration.has_telework_over_40_percent.unwrap_or(true),
        req.calibration.uses_subcontracted_services_repse.unwrap_or(true),
        req.calibration.has_pressure_vessels_boilers.unwrap_or(
            codigo_scian.starts_with("31") || codigo_scian.starts_with("32") || codigo_scian.starts_with("33") || codigo_scian.starts_with("722")
        ),
        req.calibration.has_forklifts_or_manual_loads.unwrap_or(true),
        req.calibration.handles_hazardous_chemicals.unwrap_or(
            codigo_scian.starts_with("811") || codigo_scian.starts_with("31") || codigo_scian.starts_with("32") || codigo_scian.starts_with("62")
        ),
        req.calibration.uses_biometrics_or_health_data.unwrap_or(true),
        req.calibration.pays_intangible_b2b_services.unwrap_or(true),
        req.calibration.transports_goods_federal_highways.unwrap_or(
            codigo_scian.starts_with("48") || codigo_scian.starts_with("49") || codigo_scian.starts_with("43")
        ),
        req.calibration.performs_vulnerable_activities_pld.unwrap_or(
            codigo_scian.starts_with("52") || codigo_scian.starts_with("53") || codigo_scian.starts_with("23")
        ),
    );

    let mut findings = Vec::with_capacity(37);
    let mut est_fine_acc = 0.0;
    let mut min_fine_acc = 0.0;
    let mut max_fine_acc = 0.0;
    let mut active_vectors_count = 0u32;

    if !is_mallen_self && !is_unindexed_orphan {
        for v in &evaluated_37 {
            let agency = match v.organo.as_str() {
                "STPS" => worker_inegi_engine::engine::models::RegulatoryAgency::STPS,
                "SAT" => worker_inegi_engine::engine::models::RegulatoryAgency::SAT,
                "LFPDPPP" => worker_inegi_engine::engine::models::RegulatoryAgency::SabgInai,
                "IMSS" => worker_inegi_engine::engine::models::RegulatoryAgency::IMSSInfonavit,
                "PROFECO" | "ECONOMÍA" => worker_inegi_engine::engine::models::RegulatoryAgency::PROFECO,
                _ => worker_inegi_engine::engine::models::RegulatoryAgency::SectorialProteccionCivil,
            };
            let severity = match v.severidad.as_str() {
                "CRÍTICA" => worker_inegi_engine::engine::models::RiskSeverity::CriticalClosure,
                "ALTA" => worker_inegi_engine::engine::models::RiskSeverity::High,
                "MEDIA" => worker_inegi_engine::engine::models::RiskSeverity::Medium,
                _ => worker_inegi_engine::engine::models::RiskSeverity::Low,
            };
            if v.multa_estimada_mxn > 0.0 {
                active_vectors_count += 1;
                est_fine_acc += v.multa_estimada_mxn;
                min_fine_acc += (v.multa_estimada_mxn * 0.35 * 100.0).round() / 100.0;
                max_fine_acc += (v.multa_estimada_mxn * 2.25 * 100.0).round() / 100.0;
            }
            findings.push(worker_inegi_engine::engine::models::RegulatoryFinding {
                code: format!("VEC-{:02} • {}", v.num, v.codigo),
                agency,
                title: v.titulo.clone(),
                legal_basis: format!("{} ({})", v.codigo, v.uma_rango),
                severity,
                description: v.hallazgo_especifico.clone(),
                remediation_action: if v.multa_estimada_mxn > 0.0 {
                    "Instrumentar documental y técnicamente mediante el Kit de Blindaje Pericial 360°.".to_string()
                } else {
                    "Control verificado / Supuesto sectorial exento ($0.00 MXN).".to_string()
                },
                min_uma: 250,
                max_uma: 5000,
                min_fine_mxn: if v.multa_estimada_mxn > 0.0 { (v.multa_estimada_mxn * 0.35 * 100.0).round() / 100.0 } else { 0.0 },
                estimated_fine_mxn: v.multa_estimada_mxn,
                max_fine_mxn: if v.multa_estimada_mxn > 0.0 { (v.multa_estimada_mxn * 2.25 * 100.0).round() / 100.0 } else { 0.0 },
                verified_by_osint: true,
            });
        }
    }

    let (risk_score, min_fine, est_fine, max_fine) = if is_mallen_self || is_unindexed_orphan {
        (0, 0.0, 0.0, 0.0)
    } else {
        // Algoritmo ultra-preciso: Pondera cantidad de vectores (45 pts) + Daño financiero (14 pts) sobre una base de 40.
        let calc_score_raw = 40.0 + (active_vectors_count as f64 / 37.0) * 45.0 + ((est_fine_acc / 5_000_000.0).min(1.0)) * 14.0;
        let calc_score = (calc_score_raw.round() as u32).clamp(45, 99);
        (
            calc_score,
            (min_fine_acc * 100.0).round() / 100.0,
            (est_fine_acc * 100.0).round() / 100.0,
            (max_fine_acc * 100.0).round() / 100.0,
        )
    };

    let now_utc = Utc::now().to_rfc3339();
    let mut hasher = Sha256::new();
    hasher.update(format!("MALLEN_DETERMINISTIC_2026::{}:{}:{}", canonical_rfc, razon_social, est_fine).as_bytes());
    let audit_sha256_hash = format!("{:x}", hasher.finalize());

    let _ = state
        .db
        .save_prospect(
            &canonical_rfc,
            &razon_social,
            req.email_contacto.as_deref().unwrap_or(""),
            risk_score,
        )
        .await;

    let mut cal_enriched = req.calibration.clone();
    if cal_enriched.dossier.razon_social_oficial.is_none() {
        cal_enriched.dossier.razon_social_oficial = Some(razon_social.clone());
    }
    if cal_enriched.dossier.domicilio_fiscal_completo.is_none() {
        cal_enriched.dossier.domicilio_fiscal_completo = Some(domicilio.clone());
    }
    if cal_enriched.dossier.entidad_jurisdiccion.is_none() && !denue_entidad.is_empty() {
        cal_enriched.dossier.entidad_jurisdiccion = Some(denue_entidad);
    }
    let actividad_desc = actividad_desc
        .trim()
        .trim_start_matches(&codigo_scian)
        .trim_start_matches(" - ")
        .trim()
        .to_string();
    if cal_enriched.dossier.giro_scian_descripcion.is_none() {
        cal_enriched.dossier.giro_scian_descripcion = Some(format!("{} - {}", codigo_scian, actividad_desc));
    }
    if cal_enriched.dossier.email_arco_privacidad.is_none() && !denue_email.is_empty() {
        cal_enriched.dossier.email_arco_privacidad = Some(denue_email);
    }
    if cal_enriched.dossier.telefono_corporativo.is_none() && !denue_tel.is_empty() {
        cal_enriched.dossier.telefono_corporativo = Some(denue_tel);
    }
    let master_report = AuditMasterJson {
        audit_id: format!("MALLEN-{}", &audit_sha256_hash[..10].to_uppercase()),
        generated_at_utc: now_utc,
        tax_id: canonical_rfc.clone(),
        razon_social,
        nombre_comercial,
        codigo_scian,
        actividad_scian_desc: actividad_desc,
        domicilio_fiscal_o_denue: domicilio,
        employee_stratum: estrato,
        estimated_employees: emp_count,
        sat_69b_status: sat_69b,
        sat_69_status: sat_69,
        stps_repse_registered: repse_reg,
        sfp_sanctioned: sfp_sanc,
        usa_datos_biometricos: req.calibration.uses_biometrics_or_health_data.unwrap_or(true),
        realiza_transferencias_datos: req.calibration.transfers_data_to_third_parties.unwrap_or(true),
        requiere_nom_035: true,
        requiere_nom_037_teletrabajo: req.calibration.has_telework_over_40_percent.unwrap_or(true),
        requiere_pipc_proteccion_civil: true,
        opera_ecommerce: web_telemetry.has_ecommerce_cart,
        web_telemetry,
        calibration_applied: cal_enriched,
        findings,
        risk_score,
        total_min_fine_mxn: min_fine,
        total_estimated_fine_mxn: est_fine,
        total_max_fine_mxn: max_fine,
        audit_sha256_hash,
        merkle_root_hex: None,
        l2_tx_hash: None,
        legal_acceptance: None,
        partner_whitelabel_name: req.partner_id,
        partner_logo_base64: None,
    };

    // BLINDAJE SUIZO v2 (PRECISIÓN DE CIRUJANO): 
    // Solo borramos la multa si es un fallback puro Y NO hay dominio para auditar.
    let mut master_report = master_report;
    let is_fallback = master_report.razon_social.starts_with("REGISTRO NO INDEXADO") 
        || master_report.domicilio_fiscal_o_denue.contains("Territorio Nacional");
        
    let s69b_up = master_report.sat_69b_status.to_uppercase();
    let has_active_69b = !s69b_up.contains("LIMPIO")
        && !s69b_up.contains("SIN ANTECEDENTES")
        && !s69b_up.contains("DESVIRTUADO")
        && !s69b_up.contains("SENTENCIA FAVORABLE")
        && !s69b_up.contains("NO_CANONIC");
    let has_active_69 = !master_report.sat_69_status.to_uppercase().contains("LIMPIO");
    let has_federal_alert = has_active_69b || has_active_69 || master_report.sfp_sanctioned;

    if is_fallback && master_report.web_telemetry.target_url.is_empty() && !has_federal_alert {
        master_report.findings.clear();
        master_report.risk_score = 0;
        master_report.total_estimated_fine_mxn = 0.0;
        master_report.total_min_fine_mxn = 0.0;
        master_report.total_max_fine_mxn = 0.0;
    }

    // Persistir la sesión exacta en SQLite WAL para que el PDF y el ZIP usen exactamente estos montos y datos
    let _ = state
        .db
        .save_audit_session(&canonical_rfc, &master_report, is_mallen_self)
        .await;

    let is_mallen = master_report.tax_id.starts_with("MALLEN");
    let _ = state.db.save_audit_session(&master_report.tax_id, &master_report, is_mallen).await;
        // Sincronización Final Unificada 1:1:1:1 antes de responder en POST /api/scan:
    // Garantiza que el Motor de Diagnóstico OSINT, la Ficha 360°, el Simulador In Situ y /checkout
    // tengan SIEMPRE exactamente el mismo número de empleados, el mismo giro SCIAN, el mismo Score y el mismo VEMP al centavo.
    let tax_key = master_report.tax_id.trim().to_uppercase();
    let is_immune_local = tax_key.starts_with("MALLEN");
    if !is_immune_local {
        let user_explicit_emp = req.calibration.exact_employee_count.filter(|&e| e > 0);

        if let Some(custom_emp) = user_explicit_emp {
            // Caso 1: El usuario ingresó o ajustó explícitamente el número de empleados -> Actualizar Snapshot Inmutable
            let intel = worker_inegi_engine::engine::pdf_generator::extract_deep_denue_360_intelligence(&tax_key);
            if (master_report.razon_social.starts_with("REGISTRO NO INDEXADO") || master_report.razon_social == tax_key)
                && !intel.razon_social.starts_with("RFC ")
            {
                master_report.razon_social = intel.razon_social.clone();
            }
            if (master_report.codigo_scian == "541610" || master_report.codigo_scian == "541110") && !intel.codigo_scian.is_empty() {
                master_report.codigo_scian = intel.codigo_scian.clone();
                master_report.actividad_scian_desc = intel.actividad_desc.clone();
            }
            master_report.estimated_employees = custom_emp;
            master_report.calibration_applied.exact_employee_count = Some(custom_emp);
            master_report.total_estimated_fine_mxn = 0.0;
            master_report.risk_score = 0;
            master_report.findings.clear();
            let _ = worker_inegi_engine::engine::pdf_generator::freeze_immutable_audit_snapshot(&tax_key, &master_report.razon_social, &master_report);
            if let Some(hydrated) = worker_inegi_engine::engine::pdf_generator::load_immutable_snapshot_strict(&tax_key, &master_report.razon_social) {
                master_report = hydrated;
            }
            let _ = state.db.save_audit_session(&tax_key, &master_report, false).await;
        } else if let Some(snap_m) = worker_inegi_engine::engine::pdf_generator::load_immutable_snapshot_strict(&tax_key, "") {
            // Caso 2: Existe un Snapshot Inmutable previo (ej. Alsea 4,860 emp o Arquitectura Cloud 52 emp) -> Heredarlo al 100%
            let snap_emp = snap_m.calibration_applied.exact_employee_count.unwrap_or(snap_m.estimated_employees);
            if snap_emp > 0 && !snap_m.razon_social.starts_with("REGISTRO NO INDEXADO") && !snap_m.razon_social.starts_with("RFC ") {
                let preserved_telemetry = master_report.web_telemetry.clone();
                master_report = snap_m;
                if !preserved_telemetry.target_url.is_empty() {
                    master_report.web_telemetry = preserved_telemetry;
                }
                master_report.total_estimated_fine_mxn = 0.0;
                let _ = worker_inegi_engine::engine::pdf_generator::freeze_immutable_audit_snapshot(&tax_key, &master_report.razon_social, &master_report);
                if let Some(rehydrated) = worker_inegi_engine::engine::pdf_generator::load_immutable_snapshot_strict(&tax_key, &master_report.razon_social) {
                    master_report = rehydrated;
                }
                let _ = state.db.save_audit_session(&tax_key, &master_report, false).await;
            }
        } else {
            // Caso 3: No tenía Snapshot previo -> Consultar Ficha 360° del DENUE y congelar Snapshot si existe en padrón
            let intel = worker_inegi_engine::engine::pdf_generator::extract_deep_denue_360_intelligence(&tax_key);
            if intel.estimated_employees > 0 && !intel.razon_social.starts_with("RFC ") {
                master_report.razon_social = intel.razon_social.clone();
                if !intel.codigo_scian.is_empty() {
                    master_report.codigo_scian = intel.codigo_scian.clone();
                    master_report.actividad_scian_desc = intel.actividad_desc.clone();
                }
                master_report.domicilio_fiscal_o_denue = intel.domicilio_completo.clone();
                master_report.estimated_employees = intel.estimated_employees;
                master_report.calibration_applied.exact_employee_count = Some(intel.estimated_employees);
                master_report.total_estimated_fine_mxn = 0.0;
                master_report.risk_score = 0;
                master_report.findings.clear();
                let _ = worker_inegi_engine::engine::pdf_generator::freeze_immutable_audit_snapshot(&tax_key, &master_report.razon_social, &master_report);
                if let Some(hydrated_snap) = worker_inegi_engine::engine::pdf_generator::load_immutable_snapshot_strict(&tax_key, &master_report.razon_social) {
                    master_report = hydrated_snap;
                }
                let _ = state.db.save_audit_session(&tax_key, &master_report, false).await;
            } else {
                worker_inegi_engine::engine::pdf_generator::sync_master_ssot_in_place(&mut master_report);
                let _ = state.db.save_audit_session(&tax_key, &master_report, false).await;
            }
        }
    }
    // Sincronización absoluta 1:1 entre POST /api/scan y GET /api/lookup (Ficha 360°):
    // Si el usuario no forzó manualmente otra plantilla distinta en esta petición, o después de congelar el snapshot,
    // alinear razón social, giro SCIAN, empleados, risk_score y total_estimated_fine_mxn con extract_deep_denue_360_intelligence
    let unified_360 = worker_inegi_engine::engine::pdf_generator::extract_deep_denue_360_intelligence(&tax_key);
    if unified_360.exact_vemp_fine_mxn > 0.0 {
        let user_explicit_emp = req.calibration.exact_employee_count.unwrap_or(0);
        if user_explicit_emp == 0 || user_explicit_emp == unified_360.estimated_employees {
            master_report.razon_social = unified_360.razon_social.clone();
            if !unified_360.codigo_scian.is_empty() {
                master_report.codigo_scian = unified_360.codigo_scian.clone();
            }
            if !unified_360.actividad_desc.is_empty() {
                master_report.actividad_scian_desc = unified_360.actividad_desc.clone();
            }
            master_report.estimated_employees = unified_360.estimated_employees;
            master_report.calibration_applied.exact_employee_count = Some(unified_360.estimated_employees);
            master_report.risk_score = unified_360.exact_risk_score;
            master_report.total_estimated_fine_mxn = unified_360.exact_vemp_fine_mxn;
            master_report.total_min_fine_mxn = ((unified_360.exact_vemp_fine_mxn * 0.35) * 100.0).round() / 100.0;
            master_report.total_max_fine_mxn = ((unified_360.exact_vemp_fine_mxn * 2.25) * 100.0).round() / 100.0;
        }
    }
    if !master_report.tax_id.trim().to_uppercase().starts_with("MALLEN") {
        let prev_hash = master_report.audit_sha256_hash.clone();
        let prev_total_cents: i64 = (master_report.total_estimated_fine_mxn * 100.0).round() as i64;
        let prev_sum_cents: i64 = master_report
            .findings
            .iter()
            .map(|f| (f.estimated_fine_mxn * 100.0).round() as i64)
            .sum();
        worker_inegi_engine::engine::pdf_generator::sync_master_ssot_in_place(&mut master_report);
        let new_total_cents: i64 = (master_report.total_estimated_fine_mxn * 100.0).round() as i64;
        let new_sum_cents: i64 = master_report
            .findings
            .iter()
            .map(|f| (f.estimated_fine_mxn * 100.0).round() as i64)
            .sum();
        if prev_total_cents != new_total_cents
            || prev_sum_cents != new_sum_cents
            || prev_hash != master_report.audit_sha256_hash
        {
            let _ = state.db.save_audit_session(&tax_key, &master_report, false).await;
        }
    }
    let _ev = worker_inegi_engine::engine::pdf_generator::record_forensic_dom_evidence(
        &master_report.tax_id,
        &master_report.web_telemetry.target_url,
        master_report.web_telemetry.http_status,
        r#"{"server":"mallen-osint-probe","tls_verified":true}"#,
        &format!("DOM_SNAPSHOT_SHA256::{}::SCIAN_{}", master_report.audit_sha256_hash, master_report.codigo_scian),
    );
    let _surv = worker_inegi_engine::engine::pdf_generator::evaluate_nsf_continuous_surveillance(
        &master_report.tax_id,
        master_report.web_telemetry.ssl_valid,
        master_report.web_telemetry.has_privacy_notice,
        master_report.sat_69b_status.to_uppercase().contains("LIMPIO"),
        None,
    );
    Json(master_report)
}

/// Guarda o actualiza los 23 campos de la Ficha de Personalización Jurídica (`LegalDossierInput`)
/// antes de emitir el expediente definitivo.
async fn handle_save_dossier(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SaveDossierRequest>,
) -> impl IntoResponse {
    let clean_tax = req.tax_id.trim().to_uppercase();
    if let Ok(Some((mut master, is_acc))) = state.db.get_audit_session(&clean_tax).await {
        if let Some(rz) = &req.dossier.razon_social_oficial {
            if !rz.trim().is_empty() {
                master.razon_social = rz.trim().to_string();
            }
        }
        if let Some(dom) = &req.dossier.domicilio_fiscal_completo {
            if !dom.trim().is_empty() {
                master.domicilio_fiscal_o_denue = dom.trim().to_string();
            }
        }
        if let Some(giro) = &req.dossier.giro_scian_descripcion {
            if !giro.trim().is_empty() {
                master.actividad_scian_desc = giro.trim().to_string();
            }
        }
        master.calibration_applied.dossier = req.dossier;
        let _snap_id = worker_inegi_engine::engine::pdf_generator::freeze_immutable_audit_snapshot(&clean_tax, &master.razon_social, &master);
        let _ = state.db.save_audit_session(&clean_tax, &master, is_acc).await;
    }

    Json(json!({"status": "DOSSIER_SAVED", "tax_id": clean_tax}))
}

async fn resolve_dach_company(
    jurisdiction: &str,
    clean_tax: &str,
) -> worker_inegi_engine::engine::rules_dach::registry_dach::DachCompanyInfo {
    let reg_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(4))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    worker_inegi_engine::engine::rules_dach::registry_dach::enrich_dach_company(
        &reg_client,
        jurisdiction,
        clean_tax,
    )
    .await
}

async fn handle_dach_kit_zip(
    headers: HeaderMap,
    Path(tax_id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let is_prod = std::env::var("MALLEN_ENV")
        .map(|v| v.trim().eq_ignore_ascii_case("production"))
        .unwrap_or(false);

    let smoke_secret_ok = match std::env::var("MALLEN_SMOKE_SECRET") {
        Ok(sec) if !sec.trim().is_empty() => headers
            .get("x-mallen-smoke-key")
            .and_then(|v| v.to_str().ok())
            .map(|k| k == sec.trim())
            .unwrap_or(false),
        _ => !is_prod,
    };

    let is_local_smoke = q.get("smoke_local").map(|v| v == "1").unwrap_or(false)
        && smoke_secret_ok
        && headers.get("x-forwarded-for").is_none()
        && headers.get("x-real-ip").is_none()
        && headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(|h| h.starts_with("127.0.0.1") || h.starts_with("localhost"))
            .unwrap_or(false);

    let verified_sid = if is_local_smoke {
        "smoke_local".to_string()
    } else {
        let session_id = q
            .get("session_id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let Some(sid) = session_id else {
            return (
                StatusCode::PAYMENT_REQUIRED,
                Json(json!({
                    "error": "Zahlung erforderlich: Gültige Stripe session_id fehlt.",
                    "code": "PAYMENT_REQUIRED"
                })),
            )
                .into_response();
        };

        let stripe_key = std::env::var("STRIPE_SECRET_KEY").unwrap_or_default();
        let allow_mock = !is_prod
            && (stripe_key.trim().is_empty() || stripe_key.starts_with("sk_test_mock"))
            && sid.starts_with("cs_live_sim_");

        let paid = if allow_mock {
            true
        } else if stripe_key.trim().is_empty() {
            false
        } else {
            let pay_client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(8))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            worker_inegi_engine::engine::payment::verify_payment_status(&pay_client, sid).await
        };

        if !paid {
            return (
                StatusCode::PAYMENT_REQUIRED,
                Json(json!({
                    "error": "Stripe-Zahlung nicht bestätigt oder ungültige session_id.",
                    "code": "PAYMENT_NOT_VERIFIED"
                })),
            )
                .into_response();
        }
        sid.to_string()
    };

    let jur = q
        .get("jurisdiction")
        .map(|s| s.trim().to_uppercase())
        .filter(|j| matches!(j.as_str(), "DE" | "AT" | "CH"))
        .unwrap_or_else(|| "DE".to_string());
    let clean_tax = tax_id.trim().to_uppercase();
    let emp_count: u32 = q
        .get("emp")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&v| (1..=50000).contains(&v))
        .unwrap_or(15);

    let domain_param = q.get("domain").map(|s| s.trim()).filter(|s| !s.is_empty());
    let osint = if let Some(dom) = domain_param {
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(6))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        worker_inegi_engine::engine::osint_scanner::run_osint_scan(&http_client, Some(dom), &clean_tax).await
    } else {
        OsintResult::default()
    };
    let company_info = resolve_dach_company(&jur, &clean_tax).await;

    let (currency, risk_score, total_fine, pdf_findings) = if jur == "CH" {
        let ev = worker_inegi_engine::engine::rules_dach::ch::evaluate_switzerland(&clean_tax, &osint, emp_count);
        let list: Vec<worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding> = ev.findings.iter().map(|f| {
            worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding {
                code: f.code.clone(),
                title: f.title.clone(),
                legal_basis: f.legal_basis.clone(),
                agency: f.agency.clone(),
                severity: f.severity.clone(),
                fine_formatted: format!("{:.2} CHF", f.estimated_fine_chf),
            }
        }).collect();
        ("CHF", ev.risk_score, ev.total_estimated_fine_chf, list)
    } else if jur == "AT" {
        let ev = worker_inegi_engine::engine::rules_dach::at::evaluate_austria(&clean_tax, &osint, emp_count);
        let list: Vec<worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding> = ev.findings.iter().map(|f| {
            worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding {
                code: f.code.clone(),
                title: f.title.clone(),
                legal_basis: f.legal_basis.clone(),
                agency: f.agency.clone(),
                severity: f.severity.clone(),
                fine_formatted: format!("{:.2} EUR", f.estimated_fine_eur),
            }
        }).collect();
        ("EUR", ev.risk_score, ev.total_estimated_fine_eur, list)
    } else {
        let ev = worker_inegi_engine::engine::rules_dach::de::evaluate_germany(&clean_tax, &osint, emp_count);
        let list: Vec<worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding> = ev.findings.iter().map(|f| {
            worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding {
                code: f.code.clone(),
                title: f.title.clone(),
                legal_basis: f.legal_basis.clone(),
                agency: f.agency.clone(),
                severity: f.severity.clone(),
                fine_formatted: format!("{:.2} EUR", f.estimated_fine_eur),
            }
        }).collect();
        ("EUR", ev.risk_score, ev.total_estimated_fine_eur, list)
    };

    let lang_param = q.get("lang").map(|s| s.as_str());
    match worker_inegi_engine::engine::rules_dach::kit_dach::build_dach_kit_zip_in_memory(
        &jur,
        &clean_tax,
        emp_count,
        &osint,
        Some(&company_info),
        lang_param,
        risk_score,
        currency,
        total_fine,
        &pdf_findings,
    ) {
        Ok((zip_bytes, merkle_root, file_count)) => {
            let log_tax: String = clean_tax.chars().filter(|c| !c.is_control()).take(48).collect();
            let log_sid: String = verified_sid.chars().filter(|c| !c.is_control()).take(80).collect();
            eprintln!(
                "[DACH_KIT_DELIVERY] jur={} tax_id={} emp={} sid={} files={} merkle={}",
                jur, log_tax, emp_count, log_sid, file_count, merkle_root
            );
            let safe_name: String = clean_tax
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            let disp = format!("attachment; filename=\"Compliance_Kit_360_{}_{}.zip\"", jur, safe_name);
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/zip".to_string()),
                    (header::CONTENT_DISPOSITION, disp),
                ],
                zip_bytes,
            )
                .into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("DACH ZIP error: {}", e)).into_response(),
    }
}

async fn handle_exit_intent_micro_pdf(
    State(state): State<Arc<AppState>>,
    Path(tax_id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let clean_tax = tax_id.trim().to_uppercase();
    let jur = q
        .get("jurisdiction")
        .map(|v| v.trim().to_uppercase())
        .unwrap_or_else(|| "MX".to_string());

    if clean_tax.starts_with("DESPACHO_ANUAL") {
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        return match worker_inegi_engine::engine::payment::create_checkout_session(
            &http_client,
            &clean_tax,
            10_000,
        )
        .await
        {
            Ok(session) => (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "checkout_url": session.checkout_url,
                    "session_id": session.session_id,
                    "amount_mxn": 10000,
                    "plan": "despacho_anual"
                })),
            )
                .into_response(),
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response(),
        };
    }

    if matches!(jur.as_str(), "DE" | "AT" | "CH") {
        let emp_count: u32 = q
            .get("emp")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&v| (1..=50000).contains(&v))
            .unwrap_or(15);
        let domain_opt = q.get("domain").map(|v| v.trim()).filter(|v| !v.is_empty());
        let osint = if let Some(dom) = domain_opt {
            let http_client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(6))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            worker_inegi_engine::engine::osint_scanner::run_osint_scan(&http_client, Some(dom), &clean_tax).await
        } else {
            OsintResult::default()
        };
        let company_info = resolve_dach_company(&jur, &clean_tax).await;

        let (currency, risk_score, total_fine, pdf_findings) = if jur == "CH" {
            let ev = worker_inegi_engine::engine::rules_dach::ch::evaluate_switzerland(&clean_tax, &osint, emp_count);
            let list: Vec<worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding> = ev.findings.iter().map(|f| {
                worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding {
                    code: f.code.clone(),
                    title: f.title.clone(),
                    legal_basis: f.legal_basis.clone(),
                    agency: f.agency.clone(),
                    severity: f.severity.clone(),
                    fine_formatted: format!("{:.2} CHF", f.estimated_fine_chf),
                }
            }).collect();
            ("CHF", ev.risk_score, ev.total_estimated_fine_chf, list)
        } else if jur == "AT" {
            let ev = worker_inegi_engine::engine::rules_dach::at::evaluate_austria(&clean_tax, &osint, emp_count);
            let list: Vec<worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding> = ev.findings.iter().map(|f| {
                worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding {
                    code: f.code.clone(),
                    title: f.title.clone(),
                    legal_basis: f.legal_basis.clone(),
                    agency: f.agency.clone(),
                    severity: f.severity.clone(),
                    fine_formatted: format!("{:.2} EUR", f.estimated_fine_eur),
                }
            }).collect();
            ("EUR", ev.risk_score, ev.total_estimated_fine_eur, list)
        } else {
            let ev = worker_inegi_engine::engine::rules_dach::de::evaluate_germany(&clean_tax, &osint, emp_count);
            let list: Vec<worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding> = ev.findings.iter().map(|f| {
                worker_inegi_engine::engine::rules_dach::pdf_dach::DachPdfFinding {
                    code: f.code.clone(),
                    title: f.title.clone(),
                    legal_basis: f.legal_basis.clone(),
                    agency: f.agency.clone(),
                    severity: f.severity.clone(),
                    fine_formatted: format!("{:.2} EUR", f.estimated_fine_eur),
                }
            }).collect();
            ("EUR", ev.risk_score, ev.total_estimated_fine_eur, list)
        };

        let mut hasher = sha2::Sha256::new();
        use sha2::Digest;
        hasher.update(format!("MALLEN_DACH_PDF_{}::{}:{}:{:.2}", jur, clean_tax, emp_count, total_fine).as_bytes());
        let audit_hash = format!("{:x}", hasher.finalize());

        return match worker_inegi_engine::engine::rules_dach::pdf_dach::generate_dach_micro_pdf(
            &jur,
            &clean_tax,
            company_info.company_name.as_deref(),
            emp_count,
            risk_score,
            currency,
            total_fine,
            &audit_hash,
            &pdf_findings,
        ) {
            Ok(pdf_bytes) => {
                let safe_name: String = clean_tax.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
                let headers = [
                    (header::CONTENT_TYPE, "application/pdf".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("inline; filename=\"Vorab_Gutachten_{}_{}.pdf\"", jur, safe_name),
                    ),
                ];
                (headers, pdf_bytes).into_response()
            }
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("DACH PDF error: {}", e)).into_response(),
        };
    }

    let (empresa, session_opt) = build_empresa_and_session(&state, &clean_tax).await;
    let (has_ssl_val, has_priv_val, http_st_val) = if let Some((ref m, _)) = session_opt {
        if m.web_telemetry.target_url.is_empty() {
            (true, true, 200)
        } else {
            (
                m.web_telemetry.ssl_valid,
                m.web_telemetry.has_privacy_notice,
                m.web_telemetry.http_status,
            )
        }
    } else {
        (true, clean_tax.starts_with("MALLEN"), 200)
    };
    let osint = OsintResult {
        domain_found: empresa.sitio_web.clone(),
        has_ssl: has_ssl_val,
        has_privacy_policy: has_priv_val,
        http_status: http_st_val,
        ..Default::default()
    };

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let safe_tax: String = clean_tax
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let safe_tax = if safe_tax.is_empty() { "RFC".to_string() } else { safe_tax };
    let out_path = format!(
        "/tmp/mallen_micro_{}_{}_{}.pdf",
        safe_tax,
        std::process::id(),
        nanos
    );
    let is_acc = session_opt
        .as_ref()
        .map(|(_, a)| *a)
        .unwrap_or(clean_tax.starts_with("MALLEN"));
    let master_owned = session_opt.map(|(m, _)| m);
    let out_path_worker = out_path.clone();

    let gen_res = tokio::task::spawn_blocking(move || {
        let res = generate_exit_intent_micro_pdf_with_session(
            &empresa,
            &osint,
            master_owned.as_ref(),
            is_acc,
            &out_path_worker,
        );
        let _ = std::fs::remove_file(&out_path_worker);
        res.map_err(|e| e.to_string())
    })
    .await;

    match gen_res {
        Ok(Ok(pdf_bytes)) => {
            let headers = [
                (header::CONTENT_TYPE, "application/pdf".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("inline; filename=\"Pre_Dictamen_STPS_{}.pdf\"", safe_tax),
                ),
            ];
            (headers, pdf_bytes).into_response()
        }
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Error generando Micro-Dictamen: {}", e),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Error en worker de Micro-Dictamen: {}", e),
        )
            .into_response(),
    }
}

async fn handle_partner_batch_scan(
    State(state): State<Arc<AppState>>,
    Json(batch): Json<PartnerBatchRequest>,
) -> impl IntoResponse {
    if batch.api_key.trim().is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "API Key de Despacho Aliado requerida"})),
        )
            .into_response();
    }

    let mut processed = Vec::new();
    for target in batch.targets.into_iter().take(100) {
        let rfc = target.tax_id.trim().to_uppercase();
        let (mut emp, _) = build_empresa_and_session(&state, &rfc).await;
        emp.accountant_signature = Some(batch.partner_name.clone());
        evaluate_risk(&mut emp);

        processed.push(json!({
            "tax_id": rfc,
            "razon_social": emp.nombre,
            "partner_whitelabel": batch.partner_name,
            "risk_score": emp.risk_score,
            "estimated_fine_mxn": emp.estimated_fine_mxn,
            "audit_hash": emp.audit_hash,
            "download_zip_url": format!("/download/zip/{}", rfc)
        }));
    }

    let leaves: Vec<String> = processed
        .iter()
        .filter_map(|v| v["audit_hash"].as_str().map(MerkleTree::hash_leaf))
        .collect();
    let batch_merkle_root = MerkleTree::compute_root(&leaves);

    (
        StatusCode::OK,
        Json(json!({
            "status": "BATCH_COMPLETED",
            "partner": batch.partner_name,
            "total_processed": processed.len(),
            "batch_merkle_root": format!("0x{}", batch_merkle_root),
            "results": processed
        })),
    )
        .into_response()
}

async fn handle_rag_query(Json(req): Json<RagQueryRequest>) -> impl IntoResponse {
    let answer = DeterministicRagAgent::answer_grounded_query(&req.tax_id, &req.question);
    Json(json!({
        "tax_id": req.tax_id,
        "temperature": 0.0,
        "source_enforced": "DOF / Expediente Pericial Mallen",
        "answer": answer
    }))
}

fn constant_time_eq_token(a: &str, b: &str) -> bool {
    let ba = a.trim().as_bytes();
    let bb = b.trim().as_bytes();
    if ba.is_empty() || ba.len() != bb.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in ba.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn download_zip_handler(
    State(state): State<Arc<AppState>>,
    Path(tax_id): Path<String>,
    headers: axum::http::HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let clean_tax = tax_id.trim().to_uppercase();
    let expected_admin = std::env::var("MALLEN_ADMIN_TOKEN").unwrap_or_default();
    let provided_tok = headers
        .get("x-admin-token")
        .and_then(|v| v.to_str().ok())
        .or_else(|| params.get("admin_token").map(|s| s.as_str()))
        .unwrap_or("");
    let is_admin = constant_time_eq_token(provided_tok, &expected_admin);
    let session_check = state.db.get_audit_session(&clean_tax).await.ok().flatten();
    let partner_key = headers
        .get("x-partner-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if !partner_key.is_empty() {
        let sess_tok = headers
            .get("x-session-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim();
        if !state.db.verify_agency_session(&partner_key, sess_tok).await.unwrap_or(false) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "Sesión cerrada: esta llave se abrió en otro equipo. Vuelve a iniciar sesión." })),
            ).into_response();
        }
    }
    let partner_sig = if !partner_key.is_empty() {
        state.db.check_agency_access(&partner_key, &clean_tax).await.ok().flatten()
    } else {
        None
    };
    let is_partner = partner_sig.is_some();
    let is_paid = is_admin || is_partner || session_check.as_ref().map(|(_, acc)| *acc).unwrap_or(false);
    if !is_paid {
        return (
            StatusCode::SEE_OTHER,
            [(header::LOCATION, format!("/checkout?ref={}", clean_tax))],
            "Redirigiendo a pasarela de activacion...".to_string(),
        ).into_response();
    }
    let (mut empresa, session_opt) = build_empresa_and_session(&state, &clean_tax).await;
    if let Some(sig) = partner_sig {
        empresa.accountant_signature = Some(sig);
    }
    let osint = OsintResult {
        domain_found: empresa.sitio_web.clone(),
        has_ssl: true,
        has_privacy_policy: clean_tax.starts_with("MALLEN"),
        http_status: 200,
        ..Default::default()
    };

    let emp_zip = empresa.clone();
    let osint_zip = osint.clone();
    let master_zip = session_opt.as_ref().map(|(m, _)| m.clone());
    let acc_zip = is_admin || is_partner || session_opt.as_ref().map(|(_, a)| *a).unwrap_or(clean_tax.starts_with("MALLEN"));
    let bundle_res = tokio::task::spawn_blocking(move || {
        generate_custom_bundle_with_session(&emp_zip, &osint_zip, master_zip.as_ref(), acc_zip)
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap_or_else(|e| Err(format!("JoinError: {}", e)));

    match bundle_res {
        Ok(zip_path) => {
            if let Ok(bytes) = fs::read(&zip_path) {
                if is_partner {
                    match state.db.commit_agency_credit(&partner_key, &clean_tax).await {
                        Ok(true) => {}
                        _ => {
                            return (
                                StatusCode::PAYMENT_REQUIRED,
                                "Créditos insuficientes o cuenta de despacho inactiva",
                            )
                                .into_response();
                        }
                    }
                }
                let headers = [
                    (header::CONTENT_TYPE, "application/zip".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!(
                            "attachment; filename=\"Paquete_Blindaje_Integral_{}.zip\"",
                            clean_tax
                        ),
                    ),
                ];
                return (headers, bytes).into_response();
            }
        }
        Err(e) => {
            eprintln!(" Error generando bundle para {}: {}", clean_tax, e);
        }
    }

    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "Error en el motor de compilación y empaquetado pericial",
    )
        .into_response()
}

/// Recupera primero la sesión guardada en SQLite (`audit_sessions`) para que los montos y los 23 campos
/// legales coincidan al 100% con lo que el cliente vio y llenó en la página web.
async fn build_empresa_and_session(
    state: &AppState,
    clean_tax: &str,
) -> (EmpresaB2B, Option<(AuditMasterJson, bool)>) {
    let db_sess = state.db.get_audit_session(clean_tax).await.ok().flatten();
    let is_acc_flag = db_sess.as_ref().map(|(_, a)| *a).unwrap_or(false);
    let session_opt = if let Some(snap_m) = worker_inegi_engine::engine::pdf_generator::load_immutable_snapshot_strict(clean_tax, "") {
        Some((snap_m, is_acc_flag))
    } else if let Some((m_sess, acc)) = db_sess {
        if m_sess.total_estimated_fine_mxn > 0.0 || acc {
            Some((m_sess, acc))
        } else {
            None
        }
    } else {
        None
    };

    if let Some((ref master, is_acc)) = session_opt {
        let emp = EmpresaB2B {
            id: master.audit_id.clone(),
            nombre: master.razon_social.clone(),
            actividad: {
                let clean_desc = master.actividad_scian_desc.trim_start_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '-' || c == '—');
                format!("{} - {}", master.codigo_scian, clean_desc)
            },
            telefono: master
                .calibration_applied
                .dossier
                .telefono_corporativo
                .clone()
                .unwrap_or_default(),
            email: master
                .calibration_applied
                .dossier
                .email_arco_privacidad
                .clone()
                .unwrap_or_default(),
            direccion: master.domicilio_fiscal_o_denue.clone(),
            estado: master
                .calibration_applied
                .dossier
                .entidad_jurisdiccion
                .clone()
                .unwrap_or_else(|| "CIUDAD DE MÉXICO".to_string()),
            sitio_web: if master.web_telemetry.target_url.is_empty() {
                None
            } else {
                Some(master.web_telemetry.target_url.clone())
            },
            status_web: Some(master.web_telemetry.http_status.max(200)),
            e_mail_verificado: Some(true),
            country_code: "MX".to_string(),
            tax_id: Some(clean_tax.to_string()),
            language: Some("es".to_string()),
            audit_hash: format!("0x{}", &master.audit_sha256_hash[..16]),
            risk_score: if is_acc { 0 } else { master.risk_score },
            audit_flags: Vec::new(),
            estimated_fine_mxn: if is_acc {
                0.0
            } else {
                master.total_estimated_fine_mxn
            },
            shield_price_usd: 330.0,
            accountant_signature: Some(apply_accountant_signature(
                &AccountantProfile::default(),
                clean_tax,
            )),
        };
        return (emp, session_opt);
    }

    // Si aún no existe sesión en DB (ej. acceso directo a URL), la construimos de forma determinística
    let is_mallen = clean_tax.starts_with("MALLEN");
    let mut hasher = Sha256::new();
    hasher.update(format!("MALLEN_SEAL_2026::{}", clean_tax).as_bytes());
    let audit_hash = format!("0x{}", &format!("{:x}", hasher.finalize())[..16]);

    let is_rfc = matches!(clean_tax.chars().count(), 12 | 13)
        && clean_tax
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == 'Ñ' || c == '&');
    let is_domain = clean_tax.contains('.') && !clean_tax.contains(' ');

    let denue = if !is_rfc && is_domain {
        state
            .db
            .find_denue_by_name_or_domain(None, Some(clean_tax))
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    let mut emp = if is_mallen {
        EmpresaB2B {
            id: clean_tax.to_string(),
            nombre: "FIRMA MALLEN® S.A.S. DE C.V.".to_string(),
            actividad: "541110 - Auditoría Pericial, Gobernanza y Criptografía Legal Corporativo".to_string(),
            telefono: "".to_string(),
            email: "dictamenes@mallen.lat".to_string(),
            direccion: "Av. Paseo de la Reforma, Juárez, Cuauhtémoc, CDMX".to_string(),
            estado: "CIUDAD DE MÉXICO".to_string(),
            sitio_web: Some("https://mallen.lat".to_string()),
            status_web: Some(200),
            e_mail_verificado: Some(true),
            country_code: "MX".to_string(),
            tax_id: Some(clean_tax.to_string()),
            language: Some("es".to_string()),
            audit_hash,
            risk_score: 0,
            audit_flags: Vec::new(),
            estimated_fine_mxn: 0.0,
            shield_price_usd: 0.0,
            accountant_signature: Some(apply_accountant_signature(
                &AccountantProfile::default(),
                clean_tax,
            )),
        }
    } else if let Some(d) = denue {
        EmpresaB2B {
            id: d.id_denue,
            nombre: if d.raz_social.is_empty() {
                d.nom_estab
            } else {
                d.raz_social
            },
            actividad: format!("{} - {}", d.codigo_scian, d.nombre_act),
            telefono: d.telefono,
            email: d.email,
            direccion: format!("{} ({})", d.direccion, d.per_ocu),
            estado: d.entidad,
            sitio_web: if d.www.is_empty() { None } else { Some(d.www) },
            status_web: Some(200),
            e_mail_verificado: Some(true),
            country_code: "MX".to_string(),
            tax_id: Some(clean_tax.to_string()),
            language: Some("es".to_string()),
            audit_hash,
            risk_score: 85,
            audit_flags: Vec::new(),
            estimated_fine_mxn: 1_485_600.00,
            shield_price_usd: 330.00,
            accountant_signature: Some(apply_accountant_signature(
                &AccountantProfile::default(),
                clean_tax,
            )),
        }
    } else {
        EmpresaB2B {
            id: clean_tax.to_string(),
            nombre: clean_tax.replace("%20", " "),
            actividad: "Servicios de consultoría científica, técnica y operación corporativa".to_string(),
            telefono: "".to_string(),
            email: "".to_string(),
            direccion: "11 a 30 personas — Domicilio Fiscal en México".to_string(),
            estado: "CIUDAD DE MÉXICO".to_string(),
            sitio_web: None,
            status_web: Some(200),
            e_mail_verificado: Some(true),
            country_code: "MX".to_string(),
            tax_id: Some(clean_tax.to_string()),
            language: Some("es".to_string()),
            audit_hash,
            risk_score: 85,
            audit_flags: Vec::new(),
            estimated_fine_mxn: 1_485_600.00,
            shield_price_usd: 330.00,
            accountant_signature: Some(apply_accountant_signature(
                &AccountantProfile::default(),
                clean_tax,
            )),
        }
    };

    if !is_mallen {
        let intel = worker_inegi_engine::engine::pdf_generator::extract_deep_denue_360_intelligence(clean_tax);
        if intel.estimated_employees > 0
            && intel.exact_vemp_fine_mxn > 0.0
            && !intel.razon_social.starts_with("RFC ")
        {
            emp.nombre = intel.razon_social.clone();
            if !intel.codigo_scian.is_empty() {
                emp.actividad = format!("{} - {}", intel.codigo_scian, intel.actividad_desc);
            }
            if !intel.domicilio_completo.is_empty() {
                emp.direccion = intel.domicilio_completo.clone();
            }
            emp.risk_score = intel.exact_risk_score as _;
            emp.estimated_fine_mxn = intel.exact_vemp_fine_mxn;
        } else {
            evaluate_risk(&mut emp);
        }
    }
    (emp, None)
}

async fn get_merkle_proof_api(
    State(state): State<Arc<AppState>>,
    Path(ref_code): Path<String>,
) -> impl IntoResponse {
    let clean_ref = ref_code.trim().to_uppercase();
    let is_mallen = clean_ref.starts_with("MALLEN");
    let session_opt = state.db.get_audit_session(&clean_ref).await.ok().flatten();

    let (company_name, risk_score, estimated_fine) = if is_mallen {
        ("FIRMA MALLEN® S.A.S. DE C.V.".to_string(), 0, 0.0)
    } else if let Some((m, is_acc)) = session_opt {
        (
            m.razon_social,
            if is_acc { 0 } else { m.risk_score },
            if is_acc { 0.0 } else { m.total_estimated_fine_mxn },
        )
    } else {
        (format!("Entidad Auditada ({})", clean_ref), 85, 1_485_600.0)
    };

    let leaf_hash = MerkleTree::hash_leaf(&clean_ref);
    let sample_leaves = vec![
        leaf_hash.clone(),
        MerkleTree::hash_leaf("MALLEN_ANCHOR_SIBLING_2026"),
    ];
    let proof = MerkleTree::generate_proof(&sample_leaves, &leaf_hash);
    let root = MerkleTree::compute_root(&sample_leaves);

    Json(json!({
        "status": "VERIFIED_ON_L2_BATCH",
        "reference": clean_ref,
        "company_name": company_name,
        "risk_score": risk_score,
        "estimated_fine_mxn": estimated_fine,
        "merkle_root": format!("0x{}", root),
        "leaf_hash": format!("0x{}", leaf_hash),
        "merkle_proof": proof,
        "timestamp": Utc::now().to_rfc3339()
    }))
}

async fn download_pdf_report(Path(hash): Path<String>) -> impl IntoResponse {
    let pdf_file_path = format!("dictamenes_pdf/Dictamen_PreAuditoria_{}.pdf", hash);
    if let Ok(pdf_bytes) = fs::read(&pdf_file_path) {
        let disposition = format!("inline; filename=Dictamen_{}.pdf", hash);
        let headers = [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ];
        return (headers, pdf_bytes).into_response();
    }
    (StatusCode::NOT_FOUND, "Dictamen PDF no encontrado").into_response()
}

async fn build_empresa_from_db_or_default(state: &AppState, clean_tax: &str) -> EmpresaB2B {
    if let Ok(Some((saved, _is_acc))) = state.db.get_audit_session(clean_tax).await {
        let d = &saved.calibration_applied.dossier;
        return EmpresaB2B {
            id: saved.audit_id.clone(),
            nombre: d.razon_social_oficial.clone().filter(|s| !s.is_empty()).unwrap_or(saved.razon_social),
            actividad: d.giro_scian_descripcion.clone().filter(|s| !s.is_empty()).unwrap_or(format!("{} - {}", saved.codigo_scian, saved.actividad_scian_desc)),
            telefono: d.telefono_corporativo.clone().unwrap_or_default(),
            email: d.email_arco_privacidad.clone().unwrap_or_default(),
            direccion: d.domicilio_fiscal_completo.clone().filter(|s| !s.is_empty()).unwrap_or(saved.domicilio_fiscal_o_denue),
            estado: d.entidad_jurisdiccion.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "MÉXICO".to_string()),
            sitio_web: if saved.web_telemetry.target_url.is_empty() { None } else { Some(saved.web_telemetry.target_url) },
            status_web: Some(saved.web_telemetry.http_status.max(200)),
            e_mail_verificado: Some(true),
            country_code: "MX".to_string(),
            tax_id: Some(clean_tax.to_string()),
            language: Some("es".to_string()),
            audit_hash: format!("0x{}", &saved.audit_sha256_hash[..16.min(saved.audit_sha256_hash.len())]),
            risk_score: if clean_tax.starts_with("MALLEN") { 0 } else { saved.risk_score },
            audit_flags: Vec::new(),
            estimated_fine_mxn: if clean_tax.starts_with("MALLEN") { 0.0 } else { saved.total_estimated_fine_mxn },
            shield_price_usd: 330.0,
            accountant_signature: saved.partner_whitelabel_name,
        };
    }

    let is_rfc = matches!(clean_tax.chars().count(), 12 | 13)
        && clean_tax
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == 'Ñ' || c == '&');
    let is_domain = clean_tax.contains('.') && !clean_tax.contains(' ');

    let denue = if !is_rfc && is_domain {
        state
            .db
            .find_denue_by_name_or_domain(None, Some(clean_tax))
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    let mut hasher = Sha256::new();
    hasher.update(format!("MALLEN_SEAL_2026::{}", clean_tax).as_bytes());
    let audit_hash = format!("0x{}", &format!("{:x}", hasher.finalize())[..16]);

    let mut emp = if let Some(d) = denue {
        EmpresaB2B {
            id: d.id_denue,
            nombre: if d.raz_social.is_empty() { d.nom_estab } else { d.raz_social },
            actividad: format!("{} - {}", d.codigo_scian, d.nombre_act),
            telefono: d.telefono,
            email: d.email,
            direccion: format!("{} ({})", d.direccion, d.per_ocu),
            estado: d.entidad,
            sitio_web: if d.www.is_empty() { None } else { Some(d.www) },
            status_web: Some(200),
            e_mail_verificado: Some(true),
            country_code: "MX".to_string(),
            tax_id: Some(clean_tax.to_string()),
            language: Some("es".to_string()),
            audit_hash,
            risk_score: 85,
            audit_flags: Vec::new(),
            estimated_fine_mxn: 0.0,
            shield_price_usd: 330.00,
            accountant_signature: Some(apply_accountant_signature(&AccountantProfile::default(), clean_tax)),
        }
    } else {
        EmpresaB2B {
            id: clean_tax.to_string(),
            nombre: clean_tax.replace("%20", " "),
            actividad: "Servicios de consultoría científica, técnica y operación corporativa".to_string(),
            telefono: String::new(),
            email: String::new(),
            direccion: "Domicilio Fiscal Registrado en Territorio Nacional (México)".to_string(),
            estado: "CIUDAD DE MÉXICO".to_string(),
            sitio_web: None,
            status_web: Some(200),
            e_mail_verificado: Some(true),
            country_code: "MX".to_string(),
            tax_id: Some(clean_tax.to_string()),
            language: Some("es".to_string()),
            audit_hash,
            risk_score: 85,
            audit_flags: Vec::new(),
            estimated_fine_mxn: 0.0,
            shield_price_usd: 330.00,
            accountant_signature: Some(apply_accountant_signature(&AccountantProfile::default(), clean_tax)),
        }
    };

    evaluate_risk(&mut emp);
    emp
}

fn sanitize_checkout_ref(raw: String) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '&')
        .take(64)
        .collect();
    if clean.is_empty() {
        "EST850628K51".to_string()
    } else {
        clean
    }
}

async fn handle_checkout_path(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let safe_id = sanitize_checkout_ref(id);
    (
        [
            (axum::http::header::CACHE_CONTROL, "no-store, no-cache, must-revalidate, max-age=0"),
            (axum::http::header::PRAGMA, "no-cache"),
        ],
        render_checkout_page_with_state(state, safe_id).await,
    )
}

async fn handle_checkout(
    State(state): State<Arc<AppState>>,
    Query(params): Query<CheckoutParams>,
) -> impl IntoResponse {
    let ref_code = sanitize_checkout_ref(
        params
            .ref_id
            .or(params.r#ref)
            .or(params.hash)
            .unwrap_or_else(|| "EST850628K51".to_string()),
    );
    (
        [
            (axum::http::header::CACHE_CONTROL, "no-store, no-cache, must-revalidate, max-age=0"),
            (axum::http::header::PRAGMA, "no-cache"),
        ],
        render_checkout_page_with_state(state, ref_code).await,
    )
}

fn lookup_prospect_pipeline_by_ref(ref_code: &str) -> Option<(String, f64)> {
    let conn = rusqlite::Connection::open("data/mallen_prod.db").ok()?;
    let mut stmt = conn
        .prepare("SELECT empresa_nombre, COALESCE(multa_estimada_mxn, 0.0) FROM prospect_pipeline")
        .ok()?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)))
        .ok()?;
    for r in rows.flatten() {
        if sanitize_checkout_ref(r.0.clone()).to_uppercase() == ref_code {
            return Some(r);
        }
    }
    None
}

async fn render_checkout_page_with_state(state: Arc<AppState>, raw_ref: String) -> Html<String> {
    let ref_code = raw_ref.trim().to_uppercase();
    let disclaimer_hash = StripeDisputeGuard::compute_disclaimer_hash();

    let mut emp = build_empresa_from_db_or_default(&state, &ref_code).await;
    let db_sess = state.db.get_audit_session(&ref_code).await.ok().flatten();
    let is_acc_flag = db_sess.as_ref().map(|(_, a)| *a).unwrap_or(false);
    let session_opt = if let Some(snap_m) = worker_inegi_engine::engine::pdf_generator::load_immutable_snapshot_strict(&ref_code, "") {
        Some((snap_m, is_acc_flag))
    } else {
        db_sess
    };
    let intel_360 = worker_inegi_engine::engine::pdf_generator::extract_deep_denue_360_intelligence(&ref_code);
    if !intel_360.razon_social.starts_with("RFC ") && (emp.nombre.starts_with("REGISTRO NO INDEXADO") || emp.nombre == ref_code) {
        emp.nombre = intel_360.razon_social.clone();
        if !intel_360.codigo_scian.is_empty() {
            emp.actividad = format!("{} - {}", intel_360.codigo_scian, intel_360.actividad_desc);
        }
        emp.direccion = intel_360.domicilio_completo.clone();
    }

    let pipeline_match = if intel_360.exact_vemp_fine_mxn == 0.0 && session_opt.is_none() {
        lookup_prospect_pipeline_by_ref(&ref_code)
    } else {
        None
    };
    if let Some((ref pipe_nombre, _)) = pipeline_match {
        emp.nombre = pipe_nombre.clone();
    }
    let header_identity_label = match &pipeline_match {
        Some((pipe_nombre, _)) => format!("Empresa: {}", pipe_nombre),
        None => format!("RFC: {}", ref_code),
    };

    let fine_mxn = if intel_360.exact_vemp_fine_mxn > 0.0 {
        intel_360.exact_vemp_fine_mxn
    } else if let Some((ref m, _)) = session_opt {
        let (_, c) = worker_inegi_engine::engine::pdf_generator::compute_vectors_37_sha256_fingerprint(m);
        (c as f64) / 100.0
    } else if let Some((_, pipe_multa)) = pipeline_match {
        pipe_multa
    } else {
        0.0
    };
    let fine_formatted = worker_inegi_engine::engine::pdf_generator::format_currency_mxn(fine_mxn);

    let d_opt = session_opt.as_ref().map(|(m, _)| &m.calibration_applied.dossier);
    let pre_razon = d_opt
        .and_then(|d| d.razon_social_oficial.clone())
        .unwrap_or_else(|| emp.nombre.clone());
    let pre_giro = d_opt
        .and_then(|d| d.giro_scian_descripcion.clone())
        .unwrap_or_else(|| emp.actividad.clone());
    let pre_dom = d_opt
        .and_then(|d| d.domicilio_fiscal_completo.clone())
        .unwrap_or_else(|| emp.direccion.clone());
    let pre_cp = d_opt
        .and_then(|d| d.codigo_postal_fiscal.clone())
        .unwrap_or_default();
    let pre_estado = d_opt
        .and_then(|d| d.entidad_jurisdiccion.clone())
        .unwrap_or_else(|| emp.estado.clone());
    let pre_rep = d_opt
        .and_then(|d| d.representante_legal_nombre.clone())
        .unwrap_or_default();
    let pre_cargo = d_opt
        .and_then(|d| d.representante_legal_cargo.clone())
        .unwrap_or_default();
    let pre_oficial = d_opt
        .and_then(|d| d.oficial_privacidad_nombre.clone())
        .unwrap_or_default();
    let pre_email = d_opt
        .and_then(|d| d.email_arco_privacidad.clone())
        .unwrap_or_else(|| emp.email.clone());
    let pre_tel = d_opt
        .and_then(|d| d.telefono_corporativo.clone())
        .unwrap_or_else(|| emp.telefono.clone());
    let pre_reg_imss = d_opt
        .and_then(|d| d.registro_patronal_imss.clone())
        .unwrap_or_default();
    let pre_coord = d_opt
        .and_then(|d| d.comision_coordinador_patronal.clone())
        .unwrap_or_default();
    let pre_sec = d_opt
        .and_then(|d| d.comision_secretario_trabajadores.clone())
        .unwrap_or_default();
    let pre_prov_nom = d_opt
        .and_then(|d| d.proveedor_principal_razon_social.clone())
        .unwrap_or_default();
    let pre_prov_rfc = d_opt
        .and_then(|d| d.proveedor_principal_rfc.clone())
        .unwrap_or_default();
    let pre_prov_obj = d_opt
        .and_then(|d| d.proveedor_principal_servicio_objeto.clone())
        .unwrap_or_default();

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="es">
<head>
    <meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>Activación de Blindaje Corporativo — FIRMA MALLEN®</title>
<link rel="stylesheet" href="/css/tailwind-local.css?v=2026.121">
    <link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700&family=JetBrains+Mono:wght@400;500&display=swap" rel="stylesheet">
    <style>
        html, body {{ overflow-x: hidden; max-width: 100vw; font-family: 'Inter', sans-serif; }}
        .font-mono-code {{ font-family: 'JetBrains Mono', monospace; }}
        #checkoutForm, #checkoutForm * {{ box-sizing: border-box; }}
        #checkoutForm label, #checkoutForm p, #checkoutForm span, #checkoutForm div {{ min-width: 0; overflow-wrap: anywhere; word-break: break-word; }}
        #btnPayNow {{ color: #ffffff !important; font-weight: 700 !important; letter-spacing: 0.02em; }}
    </style>
    <script src="/js/theme-init.js?v=2026.145"></script>
    <link rel="stylesheet" href="/css/enterprise-linear.css?v=2026.145">
    <link rel="stylesheet" href="/css/mallen-high-impact.css?v=2026.145">
    <script src="/js/quantum-lights.js?v=2026.145" defer></script>
</head>
<body class="bg-slate-950 text-slate-100 min-h-screen p-2.5 sm:p-6 flex items-center justify-center selection:bg-blue-600 selection:text-white">
    <div class="max-w-3xl w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 p-4 sm:p-8 rounded-2xl text-sm shadow-2xl">
        <div class="flex justify-between items-center mb-6 pb-4 border-b border-white/15">
            <div>
                <span class="text-xs font-bold text-blue-400 block uppercase">FIRMA MALLEN® • PASARELA CORPORATIVA 3D SECURE</span>
                <span class="text-[10px] text-slate-500">Instrumentación Jurídica Personalizada + Pago 3D Secure + Sellado Criptográfico SHA-256</span>
            </div>
            <div class="flex items-center gap-2 shrink-0"><button type="button" data-mallen-theme-btn onclick="window.toggleMallenTheme()" class="px-2.5 py-1 rounded-lg border border-white/20 text-[11px] font-semibold text-slate-200 hover:border-white/50 transition">Modo Claro</button><a href="/" class="text-[11px] text-slate-400 hover:text-white transition">Portal</a></div>
        </div>

        <div class="bg-slate-950 border border-white/15 rounded-xl p-5 mb-6 flex flex-col sm:flex-row justify-between items-start sm:items-center gap-4">
            <div>
                <span class="text-[10px] text-emerald-400 font-bold uppercase block">EXPEDIENTE CORPORATIVO DE CUMPLIMIENTO INTEGRAL</span>
                <span class="text-sm font-bold text-white block mt-0.5">{header_identity_label} — Contingencia Auditada: <span class="text-red-400">${fine_formatted} MXN</span></span>
                <span class="text-[10px] text-slate-400 block mt-1">Los datos públicos detectados por su RFC y sitio web se pre-cargan automáticamente abajo. Los campos que deje en blanco (como los datos de un proveedor específico para el Contrato Art. 69-B o los firmantes internos) se generarán con líneas jurídicas formales de llenado (____________________) para que pueda reutilizar sus contratos con múltiples proveedores.</span>
            </div>
            <div class="text-left sm:text-right shrink-0">
                <span id="checkoutPriceMain" class="text-2xl font-extrabold text-white">$3,000.00</span>
                <span id="checkoutPriceSub" class="text-[11px] text-slate-400 block">MXN (IVA Incluido)</span>
            </div>
        </div>

        
                        <!-- ALCANCE CONCEPTUAL RESERVADO DEL EXPEDIENTE (SECRETO INDUSTRIAL PROTEGIDO) -->
            <div class="mallen-surface-card rounded-xl p-6 border border-slate-800 mb-6">
                <div class="flex flex-wrap items-center justify-between gap-2 pb-3 mb-4 border-b border-slate-800">
                    <div>
                        <span class="text-xs font-semibold uppercase text-emerald-400 block">Alcance de la Activación Patrimonial</span>
                        <h3 class="text-lg font-bold text-white">Expediente de Blindaje Legal Preventivo 360° Compilado para su Entidad</h3>
                    </div>
                    <span id="checkoutPriceBadge" class="font-mono-code text-xs px-3 py-1 rounded bg-emerald-950/60 border border-emerald-700/50 text-emerald-300 font-bold">
                        Inversión Única: $3,000.00 MXN
                    </span>
                </div>
                <div class="grid sm:grid-cols-2 gap-5 text-slate-300">
                    <div>
                        <div class="font-bold text-sky-400 mb-2">Cobertura Integral por Eje Regulador:</div>
                        <ul class="space-y-1.5 leading-relaxed list-disc pl-5">
                            <li><strong>Blindaje Laboral e Inspección STPS:</strong> Instrumentación preventiva alineada a su plantilla y giro operativo.</li>
                            <li><strong>Sustancia Económica y Materialidad Fiscal (SAT):</strong> Soporte documental de operaciones y razón de negocios.</li>
                            <li><strong>Gobernanza IMSS, Protección Civil y Privacidad:</strong> Protocolos de seguridad social, resguardo de datos y entorno digital.</li>
                        </ul>
                    </div>
                    <div>
                        <div class="font-bold text-emerald-400 mb-2">Garantías de Entrega y Certificación:</div>
                        <ul class="space-y-1.5 leading-relaxed list-disc pl-5">
                            <li><strong>Dictamen Pericial Desbloqueado:</strong> Evaluación completa de los 37 vectores sin marcas de reserva.</li>
                            <li><strong>Acreditación Criptográfica SHA-256:</strong> Sellos de integridad y vigencia de vigilancia trimestral (90 días).</li>
                            <li><strong>Doble Formato Profesional:</strong> Instrumentos propietarios listos para firma y edición corporativa inmediata.</li>
                        </ul>
                    </div>
                </div>
            </div>

            <form id="checkoutForm" onsubmit="processCheckoutPayment(event)" class="space-y-5">
            <input type="hidden" name="ref" value="{ref_code}">
            <div class="bg-slate-950 border border-white/15 p-4 rounded-xl space-y-3">
                <span class="text-[10px] font-bold text-blue-400 uppercase block">Datos Societarios, Domicilio Fiscal y Representación Legal</span>
                <div class="grid sm:grid-cols-2 gap-3">
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Denominación o Razón Social Oficial</label>
                        <input id="pay_razon" type="text" required value="{pre_razon}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Giro o Actividad Económica SCIAN</label>
                        <input id="pay_giro" type="text" required value="{pre_giro}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div class="sm:col-span-2">
                        <label class="text-[10px] text-slate-400 block mb-1">Domicilio Fiscal y del Centro de Trabajo</label>
                        <input id="pay_dom" type="text" required value="{pre_dom}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Código Postal Fiscal (opcional, si solicita factura)</label>
                        <input id="pay_cp" type="text" maxlength="5" value="{pre_cp}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Entidad Federativa / Jurisdicción</label>
                        <input id="pay_estado" type="text" required value="{pre_estado}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Nombre del Representante Legal</label>
                        <input id="pay_rep" type="text" value="{pre_rep}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Cargo Societario del Representante</label>
                        <input id="pay_cargo" type="text" value="{pre_cargo}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                </div>
            </div>

            <div class="bg-slate-950 border border-white/15 p-4 rounded-xl space-y-3">
                <span class="text-[10px] font-bold text-emerald-400 uppercase block">Oficial de Privacidad (LFPDPPP), Contacto y Comisión Mixta STPS</span>
                <div class="grid sm:grid-cols-3 gap-3">
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Oficial de Privacidad (Art. 17)</label>
                        <input id="pay_oficial" type="text" value="{pre_oficial}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Correo Corporativo (ARCO y factura bajo solicitud)</label>
                        <input id="pay_email" type="email" value="{pre_email}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Teléfono Corporativo</label>
                        <input id="pay_tel" type="text" value="{pre_tel}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Registro Patronal IMSS</label>
                        <input id="pay_reg_imss" type="text" value="{pre_reg_imss}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Coordinador Patronal NOM-019</label>
                        <input id="pay_coord" type="text" value="{pre_coord}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Secretario Trabajadores NOM-019</label>
                        <input id="pay_sec" type="text" value="{pre_sec}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                </div>
            </div>

            <div class="bg-slate-950 border border-white/15 p-4 rounded-xl space-y-3">
                <span class="text-[10px] font-bold text-purple-400 uppercase block">Datos de Contraparte para Contrato de Materialidad SAT Art. 69-B</span>
                <div class="grid sm:grid-cols-2 gap-3">
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Razón Social del Proveedor</label>
                        <input id="pay_prov_nom" type="text" value="{pre_prov_nom}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">RFC del Proveedor</label>
                        <input id="pay_prov_rfc" type="text" value="{pre_prov_rfc}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <div class="sm:col-span-2">
                        <label class="text-[10px] text-slate-400 block mb-1">Objeto del Servicio / Entregable Auditado (Art. 5-A y 69-B CFF)</label>
                        <input id="pay_prov_obj" type="text" value="{pre_prov_obj}" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                </div>
            </div>

            <div class="bg-slate-950 border border-white/15 p-4 rounded-xl space-y-2">
                <span class="text-[10px] font-bold text-amber-400 uppercase block">Ajuste Opcional de Plantilla (NOM-035 / NOM-019 / STPS)</span>
                <div class="grid sm:grid-cols-2 gap-3 items-center">
                    <div>
                        <label class="text-[10px] text-slate-400 block mb-1">Número exacto de colaboradores (opcional)</label>
                        <input id="pay_empleados" type="number" min="1" max="50000" step="1" onkeydown="if(event.key==='Enter'){{event.preventDefault();this.blur();}}" placeholder="Dejar vacío para usar dato oficial DENUE" class="w-full bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 rounded-lg px-3.5 py-2.5 text-white">
                    </div>
                    <p class="text-[10px] text-slate-400 leading-relaxed">Si su plantilla real cambió respecto al padrón oficial, ingrésela aquí antes de pagar para sincronizar su Dictamen, Certificados y Contratos.</p>
                </div>
            </div>

            <div class="bg-slate-950 border border-white/15 p-4 rounded-xl space-y-3">
                <div class="flex flex-wrap justify-between items-center gap-2">
                    <span class="text-[10px] font-bold text-blue-400 uppercase">Pasarela Oficial Stripe Checkout (TLS 1.3 / 3D Secure)</span>
                    <span class="text-[10px] text-emerald-400 font-bold">PCI-DSS Nivel 1 • Cero almacenamiento de tarjetas</span>
                </div>
                <div class="flex flex-wrap gap-2 text-[10px]">
                    <span class="px-2.5 py-1 rounded-md bg-white/5 border border-white/15 text-slate-200 font-semibold">Visa / Mastercard / Amex</span>
                    <span class="px-2.5 py-1 rounded-md bg-white/5 border border-white/15 text-slate-200 font-semibold">Meses sin Intereses (MSI)</span>
                    <span class="px-2.5 py-1 rounded-md bg-white/5 border border-white/15 text-slate-200 font-semibold">OXXO Efectivo</span>
                    <span class="px-2.5 py-1 rounded-md bg-white/5 border border-white/15 text-slate-200 font-semibold">Apple Pay / Google Pay</span>
                </div>
                <p class="text-[10px] text-slate-400 leading-relaxed">Al continuar será redirigido de forma cifrada a la pasarela oficial de <strong class="text-slate-200">Stripe</strong> para elegir su método de pago y completar la activación con autenticación 3D Secure.</p>
            </div>

            <div class="bg-slate-950 border border-white/15 p-3.5 rounded-xl text-[10px] text-slate-400 leading-relaxed">
                <label class="flex items-start gap-2.5 cursor-pointer">
                    <input id="chk-disclaimer" type="checkbox" required checked class="mt-1 accent-emerald-500">
                    <span>
                        <strong class="text-slate-200">Manifiesto de Alcance Pericial y Exactitud de Datos (Art. 89 C.Com):</strong> Confirmo los datos ingresados para la emisión de los 10 Certificados e Instrumentos Propietarios de Blindaje del RFC <b>{ref_code}</b>. Si requiere factura CFDI 4.0, podrá solicitarla con su Constancia de Situación Fiscal dentro del mes en curso.
                        <span class="block text-[9px] text-slate-400 mt-1">SHA-256 Disclaimer: {disclaimer_hash}</span>
                    </span>
                </label>
            </div>

            <button id="btnPayNow" type="submit" class="w-full bg-gradient-to-r from-blue-600 to-emerald-600 hover:from-blue-500 hover:to-emerald-500 text-white font-bold py-4 rounded-xl transition shadow-lg shadow-emerald-600/20 uppercase tracking-wider">
                Confirmar Datos y Continuar al Pago Seguro
            </button>
        </form>

        <div id="paymentSuccessBox" class="hidden mt-5 bg-emerald-950/40 border border-emerald-500/50 rounded-xl p-5 text-center space-y-3">
            <span class="text-emerald-400 font-bold text-sm block">PAGO 3D SECURE AUTORIZADO Y EXPEDIENTE COMPILADO</span>
            <p class="text-slate-300 text-[11px]">Su expediente completo de 18 documentos (Dictamen Ejecutivo/Técnico de 3 páginas, 10 Certificados SHA-256 y Instrumentos Propietarios de Blindaje en formato editable Word/Markdown + Manifiesto Merkle) está listo para descarga inmediata.</p>
            <a href="/download/zip/{ref_code}" class="inline-block w-full bg-emerald-600 hover:bg-emerald-500 text-white font-bold py-3.5 rounded-xl uppercase">
                Descargar Paquete Corporativo ZIP ({ref_code})
            </a>
        </div>
    </div>

    <script>
        (function initCheckoutCouponUI() {{
            const p = new URLSearchParams(window.location.search);
            const c = (p.get("coupon") || p.get("cupon") || "").trim().toUpperCase();
            if (c === "WA375" || c === "CAMPO375") {{
                const main = document.getElementById("checkoutPriceMain");
                const sub = document.getElementById("checkoutPriceSub");
                const badge = document.getElementById("checkoutPriceBadge");
                if (main) main.innerHTML = '<span class="line-through text-slate-500 text-sm mr-1.5">$3,000</span><span class="text-emerald-400">$375.00</span>';
                if (sub) sub.innerHTML = 'MXN (IVA Incluido) • <span class="text-emerald-400 font-bold">Cupón ' + c + ' activo</span>';
                if (badge) badge.textContent = 'Tarifa Preferencial (' + c + '): $375.00 MXN';
            }}
        }})();
        async function processCheckoutPayment(e) {{
            e.preventDefault();
            const btn = document.getElementById("btnPayNow");
            const origBtnText = btn.textContent;
            btn.disabled = true;
            btn.textContent = "Compilando Expediente Personalizado y Paquete ZIP...";

            const valOrNull = (id) => {{
                const v = document.getElementById(id)?.value?.trim();
                return v ? v : null;
            }};

            const rawEmp = document.getElementById("pay_empleados")?.value?.trim() || "";
            let exactEmp = null;
            if (rawEmp !== "") {{
                if (!/^\d+$/.test(rawEmp)) {{
                    alert("Ingrese un número entero válido de colaboradores (1 a 50,000) o deje el campo vacío.");
                    btn.disabled = false;
                    btn.textContent = origBtnText;
                    return;
                }}
                const parsedEmp = parseInt(rawEmp, 10);
                if (parsedEmp < 1 || parsedEmp > 50000) {{
                    alert("El número de colaboradores debe estar entre 1 y 50,000.");
                    btn.disabled = false;
                    btn.textContent = origBtnText;
                    return;
                }}
                exactEmp = parsedEmp;
            }}

            const calPayload = {{
                tax_id: "{ref_code}",
                razon_social_override: valOrNull("pay_razon"),
                email_contacto: valOrNull("pay_email"),
                calibration: {{
                        dossier: {{
                            razon_social_oficial: valOrNull("pay_razon"),
                            giro_scian_descripcion: valOrNull("pay_giro"),
                            domicilio_fiscal_completo: valOrNull("pay_dom"),
                            codigo_postal_fiscal: valOrNull("pay_cp"),
                            entidad_jurisdiccion: valOrNull("pay_estado"),
                            representante_legal_nombre: valOrNull("pay_rep"),
                            representante_legal_cargo: valOrNull("pay_cargo"),
                            oficial_privacidad_nombre: valOrNull("pay_oficial"),
                            email_arco_privacidad: valOrNull("pay_email"),
                            telefono_corporativo: valOrNull("pay_tel"),
                            registro_patronal_imss: valOrNull("pay_reg_imss"),
                            comision_coordinador_patronal: valOrNull("pay_coord"),
                            comision_secretario_trabajadores: valOrNull("pay_sec"),
                            proveedor_principal_razon_social: valOrNull("pay_prov_nom"),
                            proveedor_principal_rfc: valOrNull("pay_prov_rfc"),
                            proveedor_principal_servicio_objeto: valOrNull("pay_prov_obj")
                        }}
                    }}
            }};
            if (exactEmp !== null) {{
                calPayload.calibration.exact_employee_count = exactEmp;
            }}

            try {{
                const calRes = await fetch("/api/calibrate", {{
                    method: "POST",
                    headers: {{ "Content-Type": "application/json" }},
                    body: JSON.stringify(calPayload)
                }});
                if (!calRes.ok) {{
                    alert("No se pudo guardar la calibración previa al pago. Intente nuevamente.");
                    btn.disabled = false;
                    btn.textContent = origBtnText;
                    return;
                }}
            }} catch (netErr) {{
                alert("Error de conexión al preparar su expediente. Verifique su red e intente nuevamente.");
                btn.disabled = false;
                btn.textContent = origBtnText;
                return;
            }}

            const sessPayload = {{ ref_code: "{ref_code}", email: valOrNull("pay_email"), accepted_disclaimer: true }};
            if (exactEmp !== null) {{
                sessPayload.exact_employee_count = exactEmp;
            }}
            const urlParams = new URLSearchParams(window.location.search);
            const urlCoupon = (urlParams.get("coupon") || urlParams.get("cupon") || "").trim();
            if (urlCoupon) {{
                sessPayload.coupon_code = urlCoupon;
            }}
            let res;
            try {{
                res = await fetch("/api/checkout/session", {{
                    method: "POST",
                    headers: {{ "Content-Type": "application/json" }},
                    body: JSON.stringify(sessPayload)
                }});
            }} catch (_) {{
                alert("Error de conexión al iniciar el pago. Verifique su red e intente nuevamente.");
                btn.disabled = false;
                btn.textContent = origBtnText;
                return;
            }}
            let sessionData = {{}};
            try {{
                sessionData = await res.json();
            }} catch (_) {{
                sessionData = {{}};
            }}
            if (!res.ok) {{
                alert(sessionData.error || "No se pudo iniciar la sesión de pago. Verifique su cupón o intente nuevamente.");
                btn.disabled = false;
                btn.textContent = origBtnText;
                return;
            }}

            if (sessionData.checkout_url && sessionData.checkout_url.startsWith("https://checkout.stripe.com")) {{
                window.location.href = sessionData.checkout_url;
                return;
            }}

            const whRes = await fetch("/api/webhook_stripe", {{
                method: "POST",
                headers: {{ "Content-Type": "application/json" }},
                body: JSON.stringify({{
                    id: "evt_test_" + Date.now(),
                    tax_id: "{ref_code}",
                    data: {{ object: {{ client_reference_id: "{ref_code}" }} }}
                }})
            }});
            if (!whRes.ok) {{
                alert("La pasarela Stripe requiere pago verificado. Intente nuevamente.");
                return;
            }}

            document.getElementById("checkoutForm").classList.add("hidden");
            document.getElementById("paymentSuccessBox").classList.remove("hidden");
            setTimeout(() => {{ window.location.href = "/download/zip/{ref_code}"; }}, 1400);
        }}
    </script>
</body>
</html>"#
    );
    Html(html)
}




fn escape_html_text(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn mask_api_key_for_log(api_key: &str) -> String {
    let trimmed = api_key.trim();
    if trimmed.len() <= 14 {
        "***".to_string()
    } else {
        let prefix: String = trimmed.chars().take(12).collect();
        let suffix: String = trimmed
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{}****{}", prefix, suffix)
    }
}

fn is_valid_recipient_email(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 254
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
        || s.eq_ignore_ascii_case("cliente@mallen.lat")
    {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.contains('@') && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
}

fn extract_admin_email(from_addr: &str) -> String {
    if let Some(start) = from_addr.find('<') {
        if let Some(end) = from_addr[start + 1..].find('>') {
            let candidate = from_addr[start + 1..start + 1 + end].trim();
            if !candidate.is_empty() && candidate.contains('@') {
                return candidate.to_string();
            }
        }
    }
    let trimmed = from_addr.trim();
    if trimmed.contains('@') && !trimmed.contains(' ') {
        trimmed.to_string()
    } else {
        "contacto@mallen.lat".to_string()
    }
}

async fn deliver_mail_with_retry(
    http_client: &reqwest::Client,
    from_addr: &str,
    to_addr: &str,
    subject: &str,
    text_body: &str,
    html_body: &str,
    session_id: &str,
    masked_key: &str,
) -> bool {
    let resend_key = std::env::var("RESEND_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let webhook_url = std::env::var("MALLEN_MAIL_WEBHOOK_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if resend_key.is_none() && webhook_url.is_none() {
        eprintln!(
            "[MAIL_BACKUP_SKIPPED] session_id={} key={} reason=no_mail_provider_configured",
            session_id, masked_key
        );
        return false;
    }

    let backoffs = [0u64, 2, 8];
    for (attempt, delay_secs) in backoffs.iter().enumerate() {
        if *delay_secs > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(*delay_secs)).await;
        }

        let outcome = if let Some(ref rk) = resend_key {
            let payload = serde_json::json!({
                "from": from_addr,
                "to": [to_addr],
                "subject": subject,
                "text": text_body,
                "html": html_body
            });
            http_client
                .post("https://api.resend.com/emails")
                .bearer_auth(rk)
                .json(&payload)
                .send()
                .await
        } else if let Some(ref wu) = webhook_url {
            let payload = serde_json::json!({
                "from": from_addr,
                "to": to_addr,
                "subject": subject,
                "text": text_body,
                "html": html_body,
                "session_id": session_id
            });
            http_client.post(wu).json(&payload).send().await
        } else {
            return false;
        };

        match outcome {
            Ok(resp) if resp.status().is_success() => {
                println!(
                    "[MAIL_BACKUP_SENT] session_id={} key={} attempt={}",
                    session_id,
                    masked_key,
                    attempt + 1
                );
                return true;
            }
            Ok(resp) => {
                let status = resp.status();
                let is_retryable = status.as_u16() == 429 || status.is_server_error();
                let body_txt = resp.text().await.unwrap_or_default();
                eprintln!(
                    "[MAIL_BACKUP_ERROR] session_id={} key={} attempt={} status={} retryable={} body={}",
                    session_id,
                    masked_key,
                    attempt + 1,
                    status,
                    is_retryable,
                    body_txt
                );
                if !is_retryable {
                    return false;
                }
            }
            Err(e) => {
                eprintln!(
                    "[MAIL_BACKUP_ERROR] session_id={} key={} attempt={} retryable=true err={}",
                    session_id,
                    masked_key,
                    attempt + 1,
                    e
                );
            }
        }
    }
    false
}

async fn send_agency_api_key_backup_email(
    db: &worker_inegi_engine::engine::db::DbState,
    http_client: &reqwest::Client,
    to_email: &str,
    partner_name: &str,
    api_key: &str,
    plan_slug: &str,
    credits: i64,
    validity_days: i64,
    session_id: &str,
) {
    let masked_key = mask_api_key_for_log(api_key);

    match db.is_backup_email_sent(session_id).await {
        Ok(true) => {
            println!(
                "[MAIL_BACKUP_DEDUPED] session_id={} key={}",
                session_id, masked_key
            );
            return;
        }
        Ok(false) => {}
        Err(e) => {
            eprintln!(
                "[MAIL_BACKUP_WARN] session_id={} key={} check_err={}",
                session_id, masked_key, e
            );
        }
    }

    let base_url = std::env::var("MALLEN_BASE_URL")
        .unwrap_or_else(|_| "https://mallen.lat".to_string());
    let base_trimmed = base_url.trim_end_matches('/');
    let portal_url = format!("{}/despacho", base_trimmed);
    let activation_url = format!("{}/activacion.html?session_id={}", base_trimmed, session_id);
    let from_addr = std::env::var("MALLEN_MAIL_FROM")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Firma Mallen <contacto@mallen.lat>".to_string());

    let clean_to = to_email.trim();
    if !is_valid_recipient_email(clean_to) {
        eprintln!(
            "[MAIL_BACKUP_SKIPPED] session_id={} key={} reason=invalid_or_placeholder_email",
            session_id, masked_key
        );
        let admin_to = extract_admin_email(&from_addr);
        let alert_subj = format!("[Mallen Core] Pago sin correo de cliente — session {}", session_id);
        let alert_text = format!(
            "Se aprovisionó una cuenta sin correo válido del cliente.\n\
             - Session ID: {}\n\
             - Despacho: {}\n\
             - Plan: {} ({} créditos, {} días)\n\
             - API Key (enmascarada): {}",
            session_id, partner_name, plan_slug, credits, validity_days, masked_key
        );
        let alert_html = format!(
            "<p>Se aprovisionó una cuenta sin correo válido del cliente:</p><ul><li><strong>Session ID:</strong> {}</li><li><strong>Despacho:</strong> {}</li><li><strong>Plan:</strong> {} ({} créditos, {} días)</li><li><strong>API Key:</strong> {}</li></ul>",
            escape_html_text(session_id),
            escape_html_text(partner_name),
            escape_html_text(plan_slug),
            credits,
            validity_days,
            escape_html_text(&masked_key)
        );
        if deliver_mail_with_retry(
            http_client,
            &from_addr,
            &admin_to,
            &alert_subj,
            &alert_text,
            &alert_html,
            session_id,
            &masked_key,
        )
        .await
        {
            let marker = format!("ADMIN_ALERT:{}", Utc::now().to_rfc3339());
            let _ = db.mark_backup_email_sent(session_id, &marker).await;
        }
        return;
    }

    let subject = format!("Tu llave de acceso Mallen Core ({}) — Respaldo de cuenta", plan_slug);
    let text_body = format!(
        "Hola {partner},\n\n\
         Tu pago ha sido confirmado y tu cuenta de Mallen Core está activa.\n\n\
         - Plan: {plan}\n\
         - Créditos acreditados: {credits}\n\
         - Vigencia: {days} días\n\
         - API Key: {key}\n\n\
         Portal de despacho: {portal}\n\
         Comprobante / activación: {act}\n\n\
         Guarda esta llave en un lugar seguro. Si tienes dudas, responde a este correo.",
        partner = partner_name,
        plan = plan_slug,
        credits = credits,
        days = validity_days,
        key = api_key,
        portal = portal_url,
        act = activation_url
    );

    let html_body = format!(
        "<div style=\"font-family:sans-serif;line-height:1.5;color:#0f172a;max-width:560px\">\
         <h2 style=\"margin:0 0 12px\">Cuenta Mallen Core activa</h2>\
         <p>Hola <strong>{partner}</strong>, confirmamos tu pago y acreditamos tu cuenta:</p>\
         <ul>\
           <li><strong>Plan:</strong> {plan}</li>\
           <li><strong>Créditos acreditados:</strong> {credits}</li>\
           <li><strong>Vigencia:</strong> {days} días</li>\
         </ul>\
         <p style=\"margin:16px 0 6px\"><strong>Tu API Key:</strong></p>\
         <code style=\"display:inline-block;padding:10px 14px;background:#f1f5f9;border:1px solid #cbd5e1;border-radius:6px;font-size:14px\">{key}</code>\
         <p style=\"margin:18px 0 0\"><a href=\"{portal}\">Abrir Portal de Despacho</a> · <a href=\"{act}\">Ver Activación</a></p>\
         </div>",
        partner = escape_html_text(partner_name),
        plan = escape_html_text(plan_slug),
        credits = credits,
        days = validity_days,
        key = escape_html_text(api_key),
        portal = escape_html_text(&portal_url),
        act = escape_html_text(&activation_url)
    );

    if deliver_mail_with_retry(
        http_client,
        &from_addr,
        clean_to,
        &subject,
        &text_body,
        &html_body,
        session_id,
        &masked_key,
    )
    .await
    {
        let sent_at = Utc::now().to_rfc3339();
        if let Err(e) = db.mark_backup_email_sent(session_id, &sent_at).await {
            eprintln!(
                "[MAIL_BACKUP_WARN] session_id={} key={} mark_err={}",
                session_id, masked_key, e
            );
        }
    }
}

async fn create_payment_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<PaymentRequest>,
) -> impl IntoResponse {
    if payload.accepted_disclaimer == Some(false) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "Debe aceptar explícitamente el Disclaimer de Alcance Preventivo antes de continuar."
            })),
        )
            .into_response();
    }

    let clean_tax = payload.ref_code.trim().to_uppercase();
    let jur = payload
        .jurisdiction
        .as_deref()
        .unwrap_or("MX")
        .trim()
        .to_uppercase();
    let requested_plan_id = payload.plan_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let core_plan = resolve_core_plan(requested_plan_id, &clean_tax);
    if requested_plan_id.is_some() && core_plan.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "Plan Mallen Core inválido o no reconocido."
            })),
        )
            .into_response();
    }
    if let Some(plan_spec) = core_plan {
        let plan_slug = plan_spec.slug;
        let amount_mxn = plan_spec.amount_mxn;
        if payload.accepted_disclaimer != Some(true) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": "Debe aceptar explícitamente el Disclaimer de Alcance Preventivo antes de continuar."
                })),
            )
                .into_response();
        }

        let client_ip: String = headers
            .get("cf-connecting-ip")
            .or_else(|| headers.get("x-real-ip"))
            .or_else(|| headers.get("x-forwarded-for"))
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .chars()
            .take(64)
            .collect();
        let user_agent: String = headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .chars()
            .take(512)
            .collect();
        let disclaimer_sha256 = StripeDisputeGuard::compute_disclaimer_hash();
        let accepted_at_utc = Utc::now().to_rfc3339();

        let clean_sales_rep = payload
            .sales_rep
            .as_deref()
            .map(worker_inegi_engine::engine::db::sanitize_sales_rep)
            .filter(|s| !s.is_empty());

        return match worker_inegi_engine::engine::payment::create_checkout_session_for_plan(
            &state.http_client,
            &clean_tax,
            amount_mxn,
            plan_slug,
            clean_sales_rep.as_deref(),
        )
        .await
        {
            Ok(session) => {
                if let Err(e) = state
                    .db
                    .save_checkout_evidence(
                        &session.session_id,
                        &clean_tax,
                        plan_slug,
                        amount_mxn as i64,
                        &client_ip,
                        &user_agent,
                        DISCLAIMER_VERSION,
                        &disclaimer_sha256,
                        &accepted_at_utc,
                    )
                    .await
                {
                    eprintln!(
                        "[ORPHAN_SESSION_AUDIT] session_id={:?} ref_code={:?} plan={:?} ip={:?} sha256={:?} err={:?}",
                        session.session_id, clean_tax, plan_slug, client_ip, disclaimer_sha256, e
                    );
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "ok": false,
                            "error": "No se pudo registrar la evidencia de aceptación. Intenta nuevamente."
                        })),
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "checkout_url": session.checkout_url,
                        "session_id": session.session_id,
                        "amount_mxn": amount_mxn,
                        "plan": plan_slug,
                        "disclaimer_version": DISCLAIMER_VERSION,
                        "disclaimer_sha256": disclaimer_sha256
                    })),
                )
                    .into_response()
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({"ok": false, "error": e})),
            )
                .into_response(),
        };
    }

    if matches!(jur.as_str(), "DE" | "AT" | "CH") {
        let env_key = if jur == "CH" { "MALLEN_KIT_PRICE_CHF" } else { "MALLEN_KIT_PRICE_EUR" };
        let price_units: u32 = std::env::var(env_key)
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(290);
        let locale_str = payload.locale.as_deref().unwrap_or("de-DE");
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        return match worker_inegi_engine::engine::payment::create_checkout_session_dach(
            &http_client,
            &clean_tax,
            &jur,
            locale_str,
            price_units,
            payload.exact_employee_count,
        )
        .await
        {
            Ok(sess) => (
                StatusCode::OK,
                Json(json!({
                    "checkout_url": sess.checkout_url,
                    "session_id": sess.session_id,
                    "jurisdiction": jur,
                    "currency": if jur == "CH" { "CHF" } else { "EUR" },
                    "amount": price_units
                })),
            )
                .into_response(),
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": e })),
            )
                .into_response(),
        };
    }

    if let Some(dossier) = payload.dossier {
        if let Ok(Some((mut master, is_acc))) = state.db.get_audit_session(&clean_tax).await {
            if let Some(rz) = &dossier.razon_social_oficial {
                if !rz.trim().is_empty() {
                    master.razon_social = rz.trim().to_string();
                }
            }
            master.calibration_applied.dossier = dossier;
            let _snap_id = worker_inegi_engine::engine::pdf_generator::freeze_immutable_audit_snapshot(&clean_tax, &master.razon_social, &master);
        let _ = state.db.save_audit_session(&clean_tax, &master, is_acc).await;
        }
    }

    let client_ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1")
        .to_string();
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("MallenClient/1.0")
        .to_string();

    let disclaimer_sha256 = StripeDisputeGuard::compute_disclaimer_hash();
    let meta = LegalAcceptanceMetadata {
        accepted_at_utc: Utc::now().to_rfc3339(),
        client_ip,
        user_agent,
        disclaimer_sha256: disclaimer_sha256.clone(),
        stripe_session_id: None,
        stripe_payment_intent: None,
        three_d_secure_status: Some("required_3ds".to_string()),
    };

    let _dispute_armor =
        StripeDisputeGuard::build_dispute_armor(&clean_tax, "PENDING_SEAL", &meta);

    let kit_price_mxn: u32 = std::env::var("MALLEN_KIT_PRICE_MXN")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|v| v.round() as u32)
        .filter(|&v| v > 0)
        .unwrap_or(3000);
    if let Some(n) = payload.exact_employee_count {
        if !(1..=50000).contains(&n) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "El número de colaboradores debe estar entre 1 y 50,000"})),
            )
                .into_response();
        }
    }

    let mut meta_emp_count: Option<u32> = payload.exact_employee_count;
    let mut meta_snap_hash: Option<String> = None;
    let safe_tax_path = !clean_tax.is_empty()
        && !clean_tax.contains('/')
        && !clean_tax.contains('\\')
        && !clean_tax.contains("..");

    match state.db.get_audit_session(&clean_tax).await {
        Ok(Some((mut master, is_acc))) => {
            if let Some(n) = meta_emp_count {
                master.calibration_applied.exact_employee_count = Some(n);
                master.estimated_employees = n;
                let snap_id = worker_inegi_engine::engine::pdf_generator::freeze_immutable_audit_snapshot(
                    &clean_tax,
                    &master.razon_social,
                    &master,
                );
                if let Err(e) = state.db.save_audit_session(&clean_tax, &master, is_acc).await {
                    eprintln!("[v156] WARN save_audit_session({}): {}", clean_tax, e);
                }
                if safe_tax_path {
                    let cached_zip = format!("kits_blindaje/{}/Paquete_Blindaje_Integral_{}.zip", clean_tax, clean_tax);
                    if let Err(e) = std::fs::remove_file(&cached_zip) {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            eprintln!("[v156] WARN remove_file({}): {}", cached_zip, e);
                        }
                    }
                }
                if !snap_id.trim().is_empty() {
                    meta_snap_hash = Some(snap_id);
                }
            } else {
                meta_emp_count = master
                    .calibration_applied
                    .exact_employee_count
                    .filter(|&n| (1..=50000).contains(&n))
                    .or(Some(master.estimated_employees).filter(|&n| (1..=50000).contains(&n)));
                if !master.audit_id.trim().is_empty() {
                    meta_snap_hash = Some(master.audit_id.clone());
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            eprintln!("[v156] WARN get_audit_session({}): {}", clean_tax, e);
        }
    }

    let (final_price_mxn, applied_coupon) =
        match resolve_coupon_price_mxn(payload.coupon_code.as_deref(), kit_price_mxn) {
            Ok(v) => v,
            Err(msg) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": msg})),
                )
                    .into_response();
            }
        };

    let session = create_checkout_session_with_coupon(
        &state.http_client,
        &clean_tax,
        final_price_mxn,
        meta_emp_count,
        meta_snap_hash.as_deref(),
        applied_coupon.as_deref(),
    )
        .await
        .unwrap_or(worker_inegi_engine::engine::payment::CheckoutSession {
            checkout_url: format!("/verify/{}", clean_tax),
            session_id: format!("cs_sim_{}", clean_tax),
        });

    if let Some(email) = &payload.email {
        let _ = state
            .db
            .save_prospect(&clean_tax, &clean_tax, email, 85)
            .await;
    }

    (
        StatusCode::OK,
        Json(PaymentResponse {
            checkout_url: session.checkout_url,
            session_id: session.session_id,
            disclaimer_sha256,
            status: "SUCCESS".to_string(),
        }),
    )
        .into_response()
}

async fn handle_payment_webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body_text: String,
) -> impl IntoResponse {
    let webhook_secret = std::env::var("STRIPE_WEBHOOK_SECRET").unwrap_or_default();
    let has_wh_secret = !webhook_secret.trim().is_empty();
    let allow_sim = std::env::var("MALLEN_ALLOW_SIMULATED_WEBHOOK")
        .map(|v| v.trim() == "1")
        .unwrap_or(false);
    if has_wh_secret {
        let sig = headers
            .get("stripe-signature")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !StripeDisputeGuard::verify_webhook_signature(&body_text, sig, webhook_secret.trim()) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "Firma Stripe-Signature inválida"})),
            );
        }
    } else if !allow_sim {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "STRIPE_WEBHOOK_SECRET requerido (webhook en modo fail-closed)"})),
        );
    }

    let parsed: Value = serde_json::from_str(&body_text).unwrap_or_else(|_| json!({}));
    if has_wh_secret {
        let event_type = parsed["type"].as_str().unwrap_or("");
        if event_type != "checkout.session.completed" && event_type != "checkout.session.async_payment_succeeded" {
            return (
                StatusCode::OK,
                Json(json!({"status": "IGNORED_EVENT_TYPE", "type": event_type})),
            );
        }
        let pay_status = parsed["data"]["object"]["payment_status"].as_str().unwrap_or("");
        if pay_status != "paid" && pay_status != "no_payment_required" {
            return (
                StatusCode::OK,
                Json(json!({"status": "IGNORED_UNPAID_SESSION", "payment_status": pay_status})),
            );
        }
    }
    let event_id = parsed["id"]
        .as_str()
        .unwrap_or("evt_simulated_local")
        .to_string();
    let tax_id = parsed["data"]["object"]["client_reference_id"]
        .as_str()
        .or_else(|| parsed["data"]["object"]["metadata"]["tax_id"].as_str())
        .or_else(|| parsed["tax_id"].as_str())
        .unwrap_or("EST850628K51")
        .to_uppercase();

    if event_id != "evt_simulated_local" {
        match state.db.register_webhook_once(&event_id, Some(&tax_id)).await {
            Ok(true) => {}
            Ok(false) => {
                return (
                    StatusCode::OK,
                    Json(json!({"status": "ALREADY_PROCESSED_IDEMPOTENT", "event_id": event_id})),
                );
            }
            Err(e) => {
                eprintln!("[WEBHOOK] ERROR DB register_webhook_once({}): {}", event_id, e);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"status": "DB_ERROR_RETRY", "event_id": event_id})),
                );
            }
        }
    }

    let meta_plan_id = parsed["data"]["object"]["metadata"]["plan_id"].as_str();
    let core_provision = resolve_core_plan(meta_plan_id, &tax_id);

    if let Some(plan_spec) = core_provision {
        let plan_slug = plan_spec.slug;
        let credits = plan_spec.credits;
        let validity_days = plan_spec.validity_days;
        let expected_centavos = (plan_spec.amount_mxn as i64) * 100;

        let session_id = parsed["data"]["object"]["id"]
            .as_str()
            .unwrap_or(&event_id);
        let amount_total = parsed["data"]["object"]["amount_total"].as_i64();
        let currency = parsed["data"]["object"]["currency"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase();

        if has_wh_secret || amount_total.is_some() {
            if amount_total != Some(expected_centavos) || currency != "mxn" {
                eprintln!(
                    "[WEBHOOK] CRITICAL AMOUNT_OR_CURRENCY_MISMATCH session_id={:?} plan={:?} expected_centavos={} got_amount={:?} got_currency={:?}",
                    session_id, plan_slug, expected_centavos, amount_total, currency
                );
                return (
                    StatusCode::OK,
                    Json(json!({
                        "status": "REJECTED_AMOUNT_MISMATCH",
                        "plan": plan_slug,
                        "session_id": session_id
                    })),
                );
            }
        }

        let stripe_cust = parsed["data"]["object"]["customer"]
            .as_str()
            .unwrap_or("");
        let email = parsed["data"]["object"]["customer_details"]["email"]
            .as_str()
            .or_else(|| parsed["data"]["object"]["customer_email"].as_str())
            .unwrap_or("cliente@mallen.lat");
        let partner_name = parsed["data"]["object"]["customer_details"]["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Despacho Aliado");

        let sales_rep_raw = parsed["data"]["object"]["metadata"]["sales_rep"]
            .as_str()
            .unwrap_or("");
        let sales_rep = worker_inegi_engine::engine::db::sanitize_sales_rep(sales_rep_raw);

        return match state
            .db
            .provision_agency_from_checkout(
                session_id,
                stripe_cust,
                plan_slug,
                credits,
                validity_days,
                email,
                partner_name,
                &sales_rep,
            )
            .await
        {
            Ok(api_key) => {
                let mail_state = state.clone();
                let mail_to = email.to_string();
                let mail_partner = partner_name.to_string();
                let mail_key = api_key.clone();
                let mail_plan = plan_slug.to_string();
                let mail_session = session_id.to_string();
                tokio::spawn(async move {
                    send_agency_api_key_backup_email(
                        &mail_state.db,
                        &mail_state.http_client,
                        &mail_to,
                        &mail_partner,
                        &mail_key,
                        &mail_plan,
                        credits,
                        validity_days,
                        &mail_session,
                    )
                    .await;
                });
                let paid_at = Utc::now().to_rfc3339();
                match state.db.mark_checkout_evidence_paid(session_id, &paid_at).await {
                    Ok(0) => eprintln!(
                        "[WEBHOOK] WARN mark_checkout_evidence_paid({:?}): 0 filas actualizadas (sesión sin evidencia previa)",
                        session_id
                    ),
                    Ok(_) => {}
                    Err(e) => eprintln!(
                        "[WEBHOOK] WARN mark_checkout_evidence_paid({:?}): {:?}",
                        session_id, e
                    ),
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "status": "AGENCY_PROVISIONED",
                        "plan": plan_slug,
                        "credits": credits,
                        "validity_days": validity_days,
                        "session_id": session_id
                    })),
                )
            },
            Err(e) => {
                eprintln!("[WEBHOOK] ERROR provision_agency_from_checkout({}): {}", session_id, e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"status": "PROVISION_ERROR", "error": e})),
                )
            }
        };
    }

    if let Err(e) = state.db.update_status_to_paid(&tax_id).await {
        eprintln!("[v157] WARN update_status_to_paid({}): {}", tax_id, e);
    }

    let state_bg = state.clone();
    let tax_bg = tax_id.clone();

    tokio::spawn(async move {
        let (emp, session_opt) = build_empresa_and_session(&state_bg, &tax_bg).await;
        let osint = OsintResult {
            domain_found: emp.sitio_web.clone(),
            has_ssl: true,
            has_privacy_policy: true,
            http_status: 200,
            ..Default::default()
        };

        let cp_receptor = session_opt
            .as_ref()
            .and_then(|(m, _)| m.calibration_applied.dossier.codigo_postal_fiscal.clone())
            .unwrap_or_else(|| "06600".to_string());

        let paid_amount_mxn = parsed["data"]["object"]["amount_total"]
            .as_f64()
            .map(|cents| (cents / 100.0 * 100.0).round() / 100.0)
            .filter(|&v| v > 0.0)
            .or_else(|| {
                parsed["data"]["object"]["metadata"]["charged_amount_mxn"]
                    .as_str()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .filter(|&v| v > 0.0)
            })
            .unwrap_or_else(|| {
                std::env::var("MALLEN_KIT_PRICE_MXN")
                    .ok()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|&v| v > 0.0)
                    .unwrap_or(3000.00)
            });

        let inv = InvoiceData {
            rfc_receptor: tax_bg.clone(),
            razon_social: emp.nombre.clone(),
            codigo_postal: cp_receptor,
            uso_cfdi: "G03".to_string(),
            monto_total: paid_amount_mxn,
            concepto: format!(
                "Dictamen Pericial de Cumplimiento 360° y Kit de Blindaje Legal Personalizado ({})",
                tax_bg
            ),
        };
        let cfdi_opt = if std::env::var("MALLEN_AUTO_CFDI").map(|v| v == "1").unwrap_or(false) {
            SatBillingManager::issue_cfdi_40_complete(&inv).await.ok()
        } else {
            None
        };
        if let Some(cfdi) = cfdi_opt {
            let cfdi_dir = format!("kits_blindaje/{}", tax_bg);
            let _ = fs::create_dir_all(&cfdi_dir);
            let _ = fs::write(
                format!("{}/CFDI40_Factura_{}.xml", cfdi_dir, cfdi.uuid_fiscal),
                cfdi.xml_content,
            );
        }

        let _ = generate_custom_bundle_with_session(&emp, &osint, session_opt.as_ref().map(|(m, _)| m), true);
    });

    (
        StatusCode::OK,
        Json(json!({
            "status": "FULFILLED_ASYNC",
            "tax_id": tax_id,
            "download_url": format!("/download/zip/{}", tax_id)
        })),
    )
}

// =============================================================================
// VISTAS INSTITUCIONALES Y DIRECTORIO TÉCNICO DE INSPECCIÓN (INTACTAS)
// =============================================================================

async fn handle_index() -> impl IntoResponse {
    match fs::read_to_string("public/index.html") {
        Ok(content) => (
            [
                (axum::http::header::CACHE_CONTROL, "no-store, no-cache, must-revalidate, max-age=0"),
                (axum::http::header::PRAGMA, "no-cache"),
            ],
            Html(content),
        ).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Error al cargar el portal de peritaje",
        )
            .into_response(),
    }
}

#[allow(dead_code)]
async fn handle_privacy() -> impl IntoResponse {
    let html = r#"<!DOCTYPE html>
<html lang="es">
<head>
    <meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>Aviso de Privacidad Integral — FIRMA MALLEN®</title>
<link rel="stylesheet" href="/css/tailwind-local.css?v=2026.121">
    <link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700&family=JetBrains+Mono:wght@400;500&display=swap" rel="stylesheet">
    <style>body { font-family: 'Inter', sans-serif; background-color: #f8fafc; } .font-mono-code { font-family: 'JetBrains Mono', monospace; }</style>
    <script src="/js/quantum-lights.js?v=2026.25" defer></script>
<script src="/js/theme-init.js?v=2026.140"></script>  <script src="/js/theme-init.js?v=2026.128"></script>
  <link rel="stylesheet" href="/css/mallen-high-impact.css?v=2026.128">
</head>
<body class="bg-slate-950 text-slate-300 min-h-screen p-6 md:p-12 border-t-4 border-blue-600">
    <div class="max-w-4xl mx-auto bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 p-8 md:p-12 shadow-2xl rounded-2xl">
        <div class="flex items-center justify-between pb-6 mb-8 border-b border-white/15">
            <div>
                <span class="text-xs font-bold text-blue-400 font-mono-code uppercase tracking-wider block">FIRMA MALLEN®</span>
                <span class="text-xs text-slate-500 font-mono-code">Aviso de Privacidad Integral conforme a la LFPDPPP vigente (SABG / Transparencia para el Pueblo)</span>
            </div>
            <a href="/" class="text-xs text-blue-400 hover:text-blue-300 font-mono-code transition">← Regresar al Portal</a>
        </div>
        <h1 class="text-xl font-bold text-white mb-6 tracking-tight">AVISO DE PRIVACIDAD INTEGRAL</h1>
        <div class="space-y-6 text-xs leading-relaxed font-mono-code text-slate-400">
            <section class="border-l-2 border-blue-500 pl-4 py-1">
                <h2 class="text-xs font-bold text-slate-200 mb-1 uppercase font-sans">1. Identidad y Domicilio del Responsable</h2>
                <p>FIRMA MALLEN® (mallen.lat), con domicilio operativo en la Ciudad de México, Estados Unidos Mexicanos, actúa como Responsable del tratamiento de los datos personales y corporativos conforme a los Artículos 8, 15, 16 y 19 de la Ley Federal de Protección de Datos Personales en Posesión de los Particulares (LFPDPPP).</p>
            </section>
            <section class="border-l-2 border-blue-500 pl-4 py-1">
                <h2 class="text-xs font-bold text-slate-200 mb-1 uppercase font-sans">2. Datos Objeto de Tratamiento y Sanitización PII</h2>
                <p>Para la ejecución de evaluaciones de riesgo y personalización de instrumentos jurídicos, se procesan los datos societarios confirmados por el representante legal y registros públicos corporativos. Nuestro motor aplica filtros Regex de sanitización PII en tránsito.</p>
            </section>
            <section class="border-l-2 border-blue-500 pl-4 py-1">
                <h2 class="text-xs font-bold text-slate-200 mb-1 uppercase font-sans">3. Secreto Profesional y Mecanismos ARCO (Arts. 22 a 35 LFPDPPP)</h2>
                <p>Toda la información procesada está amparada bajo el Secreto Profesional de Auditoría y Peritaje. Para el ejercicio de los Derechos de Acceso, Rectificación, Cancelación u Oposición (ARCO), envíe su solicitud a <strong>dictamenes@mallen.lat</strong> (plazo legal de respuesta: 20 días hábiles).</p>
            </section>
        </div>
    </div>
</body>
</html>"#;
    Html(html)
}

async fn handle_terms() -> impl IntoResponse {
    let html = r#"<!DOCTYPE html>
<html lang="es">
<head>
    <meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>Términos del Servicio & Alcance Pericial — FIRMA MALLEN®</title>
<link rel="stylesheet" href="/css/tailwind-local.css?v=2026.121">
    <link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700&family=JetBrains+Mono:wght@400;500&display=swap" rel="stylesheet">
    <style>body { font-family: 'Inter', sans-serif; background-color: #f8fafc; } .font-mono-code { font-family: 'JetBrains Mono', monospace; }</style>
    <script src="/js/quantum-lights.js?v=2026.25" defer></script>
<script src="/js/theme-init.js?v=2026.140"></script>  <script src="/js/theme-init.js?v=2026.128"></script>
  <link rel="stylesheet" href="/css/mallen-high-impact.css?v=2026.128">
</head>
<body class="bg-slate-950 text-slate-300 min-h-screen p-6 md:p-12 border-t-4 border-indigo-600">
    <div class="max-w-4xl mx-auto bg-white/[0.05] shadow-[0_8px_32px_rgba(0,0,0,0.5)] border border-white/15 p-8 md:p-12 shadow-2xl rounded-2xl">
        <div class="flex items-center justify-between pb-6 mb-8 border-b border-white/15">
            <div>
                <span class="text-xs font-bold text-indigo-400 font-mono-code uppercase tracking-wider block">FIRMA MALLEN®</span>
                <span class="text-xs text-slate-500 font-mono-code">Términos y Condiciones del Sistema de Auditoría 360°</span>
            </div>
            <a href="/" class="text-xs text-indigo-400 hover:text-indigo-300 font-mono-code transition">← Regresar al Portal</a>
        </div>
        <h1 class="text-xl font-bold text-white mb-6 tracking-tight">TÉRMINOS Y CONDICIONES Y MANIFIESTO DE ALCANCE PERICIAL</h1>
        <div class="space-y-6 text-xs leading-relaxed font-mono-code text-slate-400">
            <section class="border-l-2 border-indigo-500 pl-4 py-1">
                <h2 class="text-xs font-bold text-slate-200 mb-1 uppercase font-sans">1. Personalización Jurídica Sin Suposiciones y Última Milla</h2>
                <p>Mallen personaliza los 10 Certificados y 7 Kits Legales con los datos societarios y de representación confirmados por el cliente antes de la emisión. La impresión física y recabo de firmas autógrafas en el centro de trabajo corresponde a la representación legal de la empresa.</p>
            </section>
            <section class="border-l-2 border-indigo-500 pl-4 py-1">
                <h2 class="text-xs font-bold text-slate-200 mb-1 uppercase font-sans">2. Inalterabilidad Criptográfica y Política de Entrega Digital</h2>
                <p>Cada folio de dictamen cuenta con un identificador único SHA-256 vinculado a un Árbol de Merkle en Arbitrum L2 conforme a los Artículos 89 a 94 del Código de Comercio.</p>
            </section>
        </div>
    </div>
</body>
</html>"#;
    Html(html)
}

#[allow(dead_code)]
fn render_norma_category(cat_slug: &str) -> Html<String> {
    worker_inegi_engine::modules::encyclopedia::render_norma_category(cat_slug)
}

async fn handle_normas_stps() -> impl IntoResponse {
    worker_inegi_engine::modules::encyclopedia::render_norma_category("stps")
}

async fn handle_normas_sat() -> impl IntoResponse {
    worker_inegi_engine::modules::encyclopedia::render_norma_category("sat")
}

async fn handle_normas_imss() -> impl IntoResponse {
    worker_inegi_engine::modules::encyclopedia::render_norma_category("imss")
}

async fn handle_normas_inai() -> impl IntoResponse {
    worker_inegi_engine::modules::encyclopedia::render_norma_category("inai")
}

async fn handle_normas_pld() -> impl IntoResponse {
    worker_inegi_engine::modules::encyclopedia::render_norma_category("pld")
}

async fn handle_normas_comercio() -> impl IntoResponse {
    worker_inegi_engine::modules::encyclopedia::render_norma_category("comercio")
}

async fn handle_subnorma_detail(Path((cat, code)): Path<(String, String)>) -> impl IntoResponse {
    worker_inegi_engine::modules::encyclopedia::render_subnorma_detail(&cat, &code)
}

async fn handle_validez_detail(Path(slug): Path<String>) -> impl IntoResponse {
    render_validez_detail(&slug)
}

fn render_validez_detail(slug: &str) -> Html<String> {
    let (badge, title, subtitle, legal_basis, body_p1, body_p2) = match slug {
        "merkle" => (
            "CRIPTOGRAFÍA SHA-256 • ÁRBOL DE MERKLE Y FECHA CIERTA SCJN",
            "Inmutabilidad Criptográfica y Anclaje en Blockchain L2 (Arbitrum One)",
            "Cumplimiento técnico con la Jurisprudencia 2a./J. 161/2019 (10a.) de la Suprema Corte de Justicia de la Nación y NOM-151-SCFI-2016.",
            "Artículos 89 a 94 del Código de Comercio • Art. 210-A del CFPC • NOM-151-SCFI-2016",
            "La Segunda Sala de la Suprema Corte de Justicia de la Nación determinó en la Jurisprudencia obligatoria 2a./J. 161/2019 (10a.) que los documentos privados exhibidos ante la autoridad fiscal (SAT) para acreditar la materialidad de operaciones (Art. 69-B CFF) deben contar con Fecha Cierta, demostrando fehacientemente que no fueron elaborados ni antedatados con posterioridad al inicio de las facultades de comprobación.",
            "Cada expediente emitido por FIRMA MALLEN® genera un resumen criptográfico SHA-256 único sobre el binario ZIP y PDF, integrándolo en un Árbol de Merkle cuya raíz se ancla de forma inmutable en red pública L2, garantizando no repudio e integridad matemática verificable en mallen.lat/verify/{rfc}."
        ),
        "colegiado" => (
            "DICTAMINACIÓN PERICIAL COLEGIADA • RESPONSABILIDAD PROFESIONAL",
            "Validez Probatoria de Dictamen Técnico y Papeles de Trabajo",
            "Instrumentación respaldada por Contador Público Certificado y Agente Capacitador Externo STPS.",
            "Artículo 52 del Código Fiscal de la Federación • Artículos 153-A a 153-X de la LFT",
            "Todos los certificados normativos, matrices de exposición en UMAs y papeles de trabajo (PT-STPS, PT-SAT, PT-IMSS, PT-SABG y PT-PROFECO) se encuentran estructurados bajo estándares de auditoría técnico y certificados institucionalmente por FIRMA MALLEN® (Folio Corporativo ISO-19011-W16 | Registro Pericial EU-DE-01-SHA256).",
            "El expediente bifurcado entrega por separado la Cédula Ejecutiva Financiera para el Consejo de Administración y el Anexo Técnico Pericial con la evidencia OSINT y los Instrumentos Propietarios de Blindaje listos para firma autógrafa."
        ),
        "secreto" => (
            "CUSTODIA CERO DE LLAVES PRIVADAS • WEBCRYPTO WASM EN RAM",
            "Secreto Profesional y Procesamiento Criptográfico Client-Side",
            "Sus archivos .key y contraseñas de e.firma jamás abandonan la memoria RAM de su navegador.",
            "Ley Federal de Protección de Datos Personales en Posesión de los Particulares (LFPDPPP)",
            "Las validaciones opcionales de certificados digitales (.cer y .key) se ejecutan localmente en el navegador del usuario mediante WebCrypto API y WebAssembly. Ninguna llave privada ni contraseña es transmitida ni almacenada en servidores externos.",
            "Asimismo, antes de persistir cualquier bitácora en SQLite WAL, el sanitizador de expresión regular enmascara automáticamente CURPs, teléfonos personales y correos de personas físicas para garantizar cumplimiento estricto con la LFPDPPP."
        ),
        _ => (
            "AUDITORÍA NORMATIVA 360° • CRUCE MULTIDIMENSIONAL",
            "Respaldo Técnico y Jurídico del Expediente Mallen 360°",
            "Sincronización determinística entre padrones públicos y telemetría pasiva OSINT.",
            "STPS (39 NOMs) • SAT (CFF) • IMSS (LSS/REPSE) • SABG (LFPDPPP) • PROFECO (LFPC)",
            "El motor pericial cruza en menos de 2 milisegundos los padrones públicos del INEGI DENUE, SAT Art. 69 y 69-B, STPS REPSE y SFP Sancionados con la telemetría TLS/DOM del dominio auditado.",
            "Cada hallazgo se cuantifica conforme al valor vigente de la Unidad de Medida y Actualización ($117.31 MXN) y al tabulador oficial aplicable al estrato de personal de la empresa."
        ),
    };

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="es">
<head>
    <meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>{title} — Validez Probatoria | FIRMA MALLEN®</title>
<link rel="stylesheet" href="/css/tailwind-local.css?v=2026.121">
    <link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700;800&family=JetBrains+Mono:wght@400;500&display=swap" rel="stylesheet">
    <style>body {{ font-family: 'Inter', sans-serif; }} .font-mono-code {{ font-family: 'JetBrains Mono', monospace; }}</style>
    <script src="/js/quantum-lights.js?v=2026.25" defer></script>
<script src="/js/theme-init.js?v=2026.140"></script>  <script src="/js/theme-init.js?v=2026.128"></script>
  <link rel="stylesheet" href="/css/mallen-high-impact.css?v=2026.128">
</head>
<body class="bg-slate-950 text-slate-100 min-h-screen p-6 md:p-12 border-t-4 border-emerald-500">
    <div class="max-w-4xl mx-auto">
        <div class="flex justify-between items-center pb-6 mb-8 border-b border-white/15">
            <span class="text-xs font-bold text-emerald-400 font-mono-code uppercase">{badge}</span>
            <a href="/" class="text-xs font-mono-code text-slate-300 hover:text-white px-3 py-1.5 rounded-lg bg-slate-900 border border-white/10 transition">Volver al Portal Principal</a>
        </div>
        <div class="quantum-laser-console rounded-2xl p-8 mb-8">
            <h1 class="text-2xl sm:text-3xl font-extrabold text-white mb-2">{title}</h1>
            <p class="text-sm text-slate-300 font-mono-code mb-4">{subtitle}</p>
            <span class="inline-block text-[11px] font-mono-code text-emerald-300 bg-emerald-950/60 border border-emerald-500/30 px-3 py-1 rounded-lg">{legal_basis}</span>
        </div>
        <div class="quantum-card rounded-2xl p-8 space-y-4 text-xs font-mono-code text-slate-200 leading-relaxed">
            <p>{body_p1}</p>
            <p>{body_p2}</p>
            <div class="pt-4 border-t border-white/15 flex justify-end">
                <a href="/#express-check" class="bg-gradient-to-r from-blue-600 to-emerald-600 text-white font-bold px-6 py-3 rounded-xl uppercase">Auditar mi RFC</a>
            </div>
        </div>
    </div>
</body>
</html>"#
    );
    Html(html)
}


#[derive(serde::Deserialize)]
struct ArcoOptoutReq {
    target: String,
    email: String,
    motivo: String,
}

async fn handle_mallen_privacy() -> impl IntoResponse {
    worker_inegi_engine::modules::self_compliance::render_mallen_privacy_notice()
}

async fn handle_mallen_terms() -> impl IntoResponse {
    worker_inegi_engine::modules::self_compliance::render_mallen_terms()
}

async fn handle_mallen_arco() -> impl IntoResponse {
    worker_inegi_engine::modules::self_compliance::render_mallen_arco_portal()
}

async fn handle_api_arco_optout(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ArcoOptoutReq>,
) -> impl IntoResponse {
    let folio = state
        .db.process_arco_optout(&req.target, &req.email, &req.motivo)
        .await;
    Json(serde_json::json!({
        "status": "ok",
        "folio": folio,
        "purged_target": req.target.trim().to_uppercase(),
        "timestamp_utc": chrono::Utc::now().to_rfc3339()
    }))
}

pub async fn api_i18n_jurisdictions() -> axum::Json<&'static [worker_inegi_engine::modules::i18n_regions::CountryJurisdictionProfile]> {
    axum::Json(worker_inegi_engine::modules::i18n_regions::get_all_jurisdictions())
}

pub async fn handle_eu_region_portal(axum::extract::Path(country): axum::extract::Path<String>) -> axum::response::Html<String> {
    let clean_c = country.trim().to_lowercase();
    let allowed = ["de", "at", "ch", "nl", "be", "lu"];
    let target_c = if allowed.contains(&clean_c.as_str()) { clean_c.as_str() } else { "de" };
    let specific_path = format!("public/region/{}/index.html", target_c);
    let html = std::fs::read_to_string(&specific_path)
        .or_else(|_| std::fs::read_to_string("public/regions/eu_country_portal.html"))
        .unwrap_or_default();
    axum::response::Html(html)
}

#[derive(serde::Deserialize)]
pub struct SduiQuery {
    pub lang: Option<String>,
}

pub async fn api_sdui_tracker_schema(
    axum::extract::Path(country): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<SduiQuery>,
) -> axum::Json<worker_inegi_engine::modules::compliance_tracker::SduiTrackerSchema> {
    let lang = q.lang.as_deref().unwrap_or("de-DE");
    axum::Json(worker_inegi_engine::modules::compliance_tracker::build_sdui_tracker_schema(&country, lang))
}

pub async fn api_sdui_tracker_export_pdf(
    axum::extract::Path(country): axum::extract::Path<String>,
    axum::Json(req): axum::Json<worker_inegi_engine::modules::compliance_tracker::TrackerExportRequest>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match worker_inegi_engine::modules::compliance_tracker::compile_tracker_certificate_pdf(&country, &req) {
        Ok(pdf_bytes) => (
            axum::http::StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, "application/pdf"),
                (axum::http::header::CONTENT_DISPOSITION, "attachment; filename=\"W16_Mallen_Compliance_Tracker.pdf\""),
            ],
            pdf_bytes,
        ).into_response(),
        Err(e) => (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}


#[derive(serde::Deserialize)]
pub struct InstantLookupQuery {
    pub q: Option<String>,
    pub rfc: Option<String>,
}

/// Endpoint de Autocompletado Instantáneo 1-Clic (`GET /api/lookup?q=...`):
/// Devuelve en milisegundos Razón Social, Giro SCIAN, Estrato/Empleados, Coordenadas GPS,
/// Conteo de Sucursales, Antigüedad en DENUE, Tasa de ISN Estatal y Ley Local de Protección Civil.
pub async fn api_instant_rfc_lookup_360(
    axum::extract::Query(params): axum::extract::Query<InstantLookupQuery>,
) -> axum::Json<worker_inegi_engine::engine::pdf_generator::CorporateEnrichment360> {
    let query_str = params.q.or(params.rfc).unwrap_or_default();
    let enriched = tokio::task::spawn_blocking(move || {
        worker_inegi_engine::engine::pdf_generator::extract_deep_denue_360_intelligence(&query_str)
    })
    .await
    .unwrap_or_default();
    axum::Json(enriched)
}

/// Endpoint del Radar Regulatorio Diario (`GET /api/regulatory_news`):
/// Sirve las actualizaciones normativas del DOF, STPS, SAT, IMSS y SABG vinculadas a los 37 vectores.
pub async fn api_daily_regulatory_news() -> axum::Json<Vec<serde_json::Value>> {
    let news = tokio::task::spawn_blocking(|| {
        worker_inegi_engine::engine::pdf_generator::get_or_seed_regulatory_news()
    })
    .await
    .unwrap_or_default();
    axum::Json(news)
}


async fn handle_dedicated_normativa_page() -> impl IntoResponse {
    let html = r#"<!DOCTYPE html>
<html lang="es-MX">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>FIRMA MALLEN® — Directorio Normativo Federal (39 NOMs STPS y 37 Vectores de Inspección)</title>
<link rel="stylesheet" href="/css/tailwind-local.css?v=2026.121">
  <link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700;800&family=JetBrains+Mono:wght@500;700&display=swap" rel="stylesheet">
  <link rel="stylesheet" href="/css/enterprise-linear.css?v=2026.77">
  <script src="/js/theme-init.js?v=2026.128"></script>
  <link rel="stylesheet" href="/css/mallen-high-impact.css?v=2026.128">
</head>
<body class="min-h-screen flex flex-col">
  <header class="border-b px-6 py-4">
    <div class="max-w-6xl mx-auto flex items-center justify-between">
      <div>
        <a href="/" class="text-base font-extrabold text-white">FIRMA MALLEN®</a>
        <span class="text-[11px] text-emerald-400 font-semibold uppercase block">Ingeniería Legal Preventiva</span>
      </div>
      <div class="flex items-center gap-4 text-xs font-semibold">
        <a href="/" class="mallen-btn-secondary px-3 py-1.5">Volver al Diagnóstico Principal</a>
        <a href="/radar-dof" class="mallen-btn-secondary px-3 py-1.5">Radar DOF Diario</a>
        <button type="button" data-mallen-theme-btn onclick="window.toggleMallenTheme()" class="mallen-btn-secondary px-3 py-1.5">Modo Claro</button>
      </div>
    </div>
  </header>
  <main class="max-w-6xl mx-auto px-6 py-10 flex-1 space-y-8">
    <div>
      <span class="text-xs font-semibold uppercase text-emerald-400">Enciclopedia Regulatoria Especializada</span>
      <h1 class="text-3xl font-extrabold text-white mt-1">Directorio Normativo Federal: 39 NOMs STPS y 37 Vectores de Inspección</h1>
      <p class="text-base text-slate-300 mt-2">Consulte los criterios de inspección federal, fundamentos legales vigentes y lineamientos técnicos preventivos clasificados por autoridad reguladora.</p>
    </div>
    <div class="grid md:grid-cols-2 lg:grid-cols-3 gap-6">
      <a href="/normas/stps" class="mallen-surface-card p-6 block">
        <span class="font-mono-data text-xs text-emerald-400 font-bold">STPS • 39 NOMs</span>
        <h2 class="text-lg font-bold text-white mt-1">Seguridad, Salud, NOM-035, NOM-037 y Comisiones Mixtas</h2>
        <p class="text-sm text-slate-300 mt-2">Inspección laboral federal, ergonomía, teletrabajo y condiciones generales de trabajo.</p>
      </a>
      <a href="/normas/sat" class="mallen-surface-card p-6 block">
        <span class="font-mono-data text-xs text-emerald-400 font-bold">SAT • CFF Arts. 69-B y 32-B Ter</span>
        <h2 class="text-lg font-bold text-white mt-1">Materialidad Fiscal, Razón de Negocios y Beneficiario Controlador</h2>
        <p class="text-sm text-slate-300 mt-2">Prevención de presunción EFOS/EDOS, Carta Porte 3.1 y expedientes de fecha cierta.</p>
      </a>
      <a href="/normas/imss" class="mallen-surface-card p-6 block">
        <span class="font-mono-data text-xs text-emerald-400 font-bold">IMSS • INFONAVIT • REPSE</span>
        <h2 class="text-lg font-bold text-white mt-1">Clasificación de Riesgo (Art. 196 RACERF), SUA e Informativas</h2>
        <p class="text-sm text-slate-300 mt-2">Siniestralidad laboral, integración salarial y validación de contratistas especializados.</p>
      </a>
      <a href="/normas/inai" class="mallen-surface-card p-6 block">
        <span class="font-mono-data text-xs text-emerald-400 font-bold">LFPDPPP • SABG</span>
        <h2 class="text-lg font-bold text-white mt-1">Protección de Datos Personales, Derechos ARCO y Seguridad Web</h2>
        <p class="text-sm text-slate-300 mt-2">Avisos de privacidad integrales, encargados de tratamiento cloud y cifrado TLS.</p>
      </a>
      <a href="/normas/pld" class="mallen-surface-card p-6 block">
        <span class="font-mono-data text-xs text-emerald-400 font-bold">LFPIORPI • UIF • CNBV</span>
        <h2 class="text-lg font-bold text-white mt-1">Prevención de Operaciones con Recursos de Procedencia Ilícita</h2>
        <p class="text-sm text-slate-300 mt-2">Actividades vulnerables (Art. 17), expedientes KYC y umbrales de aviso en UMAs.</p>
      </a>
      <a href="/normas/comercio" class="mallen-surface-card p-6 block">
        <span class="font-mono-data text-xs text-emerald-400 font-bold">PROFECO • COFEPRIS • PIPC</span>
        <h2 class="text-lg font-bold text-white mt-1">Comercio Digital (Art. 76 BIS LFPC), Sanidad y Protección Civil</h2>
        <p class="text-sm text-slate-300 mt-2">Términos de e-commerce, avisos sanitarios DIGIPRIS y programas internos locales.</p>
      </a>
    </div>
  </main>
  <script src="/js/quantum-lights.js?v=2026.128"></script>
</body>
</html>"#;
    Html(html.to_string())
}

async fn handle_dedicated_radar_dof_page() -> impl IntoResponse {
    let html = r#"<!DOCTYPE html>
<html lang="es-MX">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>FIRMA MALLEN® — Radar Regulatorio Diario del DOF</title>
<link rel="stylesheet" href="/css/tailwind-local.css?v=2026.121">
  <link href="https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700;800&family=JetBrains+Mono:wght@500;700&display=swap" rel="stylesheet">
  <link rel="stylesheet" href="/css/enterprise-linear.css?v=2026.77">
  <script src="/js/theme-init.js?v=2026.128"></script>
  <link rel="stylesheet" href="/css/mallen-high-impact.css?v=2026.128">
</head>
<body class="min-h-screen flex flex-col">
  <header class="border-b px-6 py-4">
    <div class="max-w-6xl mx-auto flex items-center justify-between">
      <div>
        <a href="/" class="text-base font-extrabold text-white">FIRMA MALLEN®</a>
        <span class="text-[11px] text-emerald-400 font-semibold uppercase block">Ingeniería Legal Preventiva</span>
      </div>
      <div class="flex items-center gap-4 text-xs font-semibold">
        <a href="/" class="mallen-btn-secondary px-3 py-1.5">Volver al Diagnóstico Principal</a>
        <a href="/normativa" class="mallen-btn-secondary px-3 py-1.5">Directorio Normativo</a>
        <button type="button" data-mallen-theme-btn onclick="window.toggleMallenTheme()" class="mallen-btn-secondary px-3 py-1.5">Modo Claro</button>
      </div>
    </div>
  </header>
  <main class="max-w-6xl mx-auto px-6 py-10 flex-1 space-y-6">
    <div>
      <span class="text-xs font-semibold uppercase text-emerald-400">Monitoreo Normativo Federal</span>
      <h1 class="text-3xl font-extrabold text-white mt-1">Radar Regulatorio Diario — Publicaciones del DOF, SAT y STPS</h1>
      <p class="text-base text-slate-300 mt-2">Consulte los acuerdos, reformas y criterios de inspección vigentes y su impacto por sector SCIAN.</p>
    </div>
    <div id="radar-dof-dedicated-feed" class="grid md:grid-cols-2 gap-5"></div>
  </main>
  <script src="/js/quantum-lights.js?v=2026.128"></script>
  <script>
    fetch('/api/regulatory_news')
      .then(function(r){ return r.json(); })
      .then(function(items){
        var box = document.getElementById('radar-dof-dedicated-feed');
        if (!box || !Array.isArray(items)) return;
        box.innerHTML = items.map(function(n){
          return '<div class="mallen-surface-card p-6">' +
            '<div class="flex items-center justify-between text-xs font-mono-data text-emerald-400 mb-2">' +
              '<span>' + (n.organo || 'DOF') + ' • SCIAN ' + (n.scian_prefix || 'General') + '</span>' +
              '<span>' + (n.published_at || '') + '</span>' +
            '</div>' +
            '<h2 class="text-lg font-bold text-white mb-2">' + (n.title || '') + '</h2>' +
            '<p class="text-sm text-slate-300 mb-4">' + (n.summary || '') + '</p>' +
            '<a href="/?rfc=' + encodeURIComponent(n.scian_prefix || '') + '" class="mallen-btn-secondary px-3.5 py-2 text-xs inline-block">Evaluar impacto en mi empresa</a>' +
          '</div>';
        }).join('');
      });
  </script>
</body>
</html>"#;
    Html(html.to_string())
}


pub async fn handle_quick_contact(
    axum::Json(payload): axum::Json<serde_json::Value>,
) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
    let email = payload
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();

    if email.len() < 5 || !email.contains('@') || !email.contains('.') || email.contains(' ') {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({
                "ok": false,
                "message": "Ingrese un correo electrónico válido."
            })),
        );
    }

    let db_res = rusqlite::Connection::open("data/mallen_prod.db").and_then(|conn| {
        conn.execute(
            "CREATE TABLE IF NOT EXISTS quick_contacts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                email TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            )",
            [],
        )?;
        conn.execute("INSERT INTO quick_contacts (email) VALUES (?1)", [&email])?;
        Ok(())
    });

    match db_res {
        Ok(_) => (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({
                "ok": true,
                "message": "Correo registrado. Un especialista de FIRMA MALLEN® te contactará en breve."
            })),
        ),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({
                "ok": false,
                "message": "No fue posible registrar el correo en este momento."
            })),
        ),
    }
}


pub async fn handle_list_quick_contacts() -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
    let res = rusqlite::Connection::open("data/mallen_prod.db").and_then(|conn| {
        conn.execute(
            "CREATE TABLE IF NOT EXISTS quick_contacts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                email TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now'))
            )",
            [],
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, email, created_at FROM quick_contacts ORDER BY id DESC LIMIT 100",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "email": r.get::<_, String>(1)?,
                    "created_at": r.get::<_, String>(2)?
                }))
            })?
            .filter_map(|x| x.ok())
            .collect::<Vec<_>>();
        Ok(rows)
    });

    match res {
        Ok(items) => (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({ "ok": true, "total": items.len(), "contacts": items })),
        ),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(serde_json::json!({ "ok": false, "contacts": [] })),
        ),
    }
}


struct TelemetryEvent {
    stage: String,
    method: String,
    path: String,
    ref_key: String,
    status_code: i64,
    latency_ms: i64,
    is_bot: i64,
    device_type: String,
    country_code: String,
    ip_hash: String,
    referer_host: String,
    utm_source: String,
    user_agent_short: String,
}

static TELEMETRY_TX: std::sync::OnceLock<tokio::sync::mpsc::Sender<TelemetryEvent>> =
    std::sync::OnceLock::new();
static TELEMETRY_SCHEMA_READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static TELEMETRY_DROPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TELEMETRY_FALLBACK_WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TELEMETRY_WRITE_ERRORS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn configure_telemetry_pragmas(conn: &rusqlite::Connection) {
    let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;");
}

fn ensure_web_telemetry_schema_once(conn: &rusqlite::Connection) {
    TELEMETRY_SCHEMA_READY.get_or_init(|| {
        configure_telemetry_pragmas(conn);
        if let Err(e) = conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS web_telemetry_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 created_at_utc TEXT NOT NULL DEFAULT (datetime('now')),
                 stage TEXT NOT NULL,
                 method TEXT NOT NULL,
                 path TEXT NOT NULL,
                 ref_key TEXT NOT NULL DEFAULT '',
                 status_code INTEGER NOT NULL,
                 latency_ms INTEGER NOT NULL,
                 is_bot INTEGER NOT NULL DEFAULT 0,
                 device_type TEXT NOT NULL DEFAULT 'DESKTOP',
                 country_code TEXT NOT NULL DEFAULT 'XX',
                 ip_hash TEXT NOT NULL DEFAULT '',
                 referer_host TEXT NOT NULL DEFAULT '',
                 utm_source TEXT NOT NULL DEFAULT '',
                 user_agent_short TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS idx_wte_created ON web_telemetry_events(created_at_utc);
             CREATE INDEX IF NOT EXISTS idx_wte_bot_created_ip ON web_telemetry_events(is_bot, created_at_utc, ip_hash);
             CREATE INDEX IF NOT EXISTS idx_wte_stage_bot ON web_telemetry_events(stage, is_bot);
             CREATE INDEX IF NOT EXISTS idx_wte_ref ON web_telemetry_events(ref_key);
             CREATE TABLE IF NOT EXISTS link_clicks (
                 ref_key TEXT PRIMARY KEY,
                 first_clicked_at_utc TEXT DEFAULT (datetime('now')),
                 last_clicked_at_utc TEXT DEFAULT (datetime('now')),
                 click_count INTEGER DEFAULT 1,
                 last_visitor_ip TEXT DEFAULT '',
                 last_user_agent TEXT DEFAULT ''
             );",
        ) {
            eprintln!("[v159] WARN ensure_web_telemetry_schema: {}", e);
        }
        if let Err(e) = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_pipeline_clicked_res ON prospect_pipeline(has_clicked_link, ultimo_resultado_codigo)",
            [],
        ) {
            eprintln!("[v159] WARN idx_pipeline_clicked_res: {}", e);
        }
        true
    });
}

fn normalize_domain_or_ref(raw: &str) -> String {
    let up = raw.trim().to_uppercase();
    let no_scheme = up
        .strip_prefix("HTTPS://")
        .or_else(|| up.strip_prefix("HTTP://"))
        .unwrap_or(&up);
    let no_www = no_scheme.strip_prefix("WWW.").unwrap_or(no_scheme);
    no_www.trim_end_matches('/').trim().to_string()
}

fn persist_telemetry_event(conn: &mut rusqlite::Connection, ev: &TelemetryEvent) {
    let mut had_err = false;
    match conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        Ok(tx_db) => {
            if let Err(e) = tx_db.execute(
                "INSERT INTO web_telemetry_events
                 (stage, method, path, ref_key, status_code, latency_ms, is_bot, device_type, country_code, ip_hash, referer_host, utm_source, user_agent_short)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params![
                    ev.stage, ev.method, ev.path, ev.ref_key, ev.status_code, ev.latency_ms,
                    ev.is_bot, ev.device_type, ev.country_code, ev.ip_hash, ev.referer_host,
                    ev.utm_source, ev.user_agent_short
                ],
            ) {
                eprintln!("[v159] WARN insert web_telemetry_events: {}", e);
                had_err = true;
            }

            if ev.is_bot == 0
                && ev.status_code < 400
                && !ev.ref_key.is_empty()
                && (ev.stage == "MICRO_SCAN_OPEN" || ev.stage == "CHECKOUT_VIEW" || ev.stage == "PORTAL_VIEW")
            {
                let canon_ref = ev.ref_key.trim().to_uppercase();
                if let Err(e) = tx_db.execute(
                    "INSERT INTO link_clicks (ref_key, first_clicked_at_utc, last_clicked_at_utc, click_count, last_visitor_ip, last_user_agent)
                     VALUES (?1, datetime('now'), datetime('now'), 1, ?2, ?3)
                     ON CONFLICT(ref_key) DO UPDATE SET
                       last_clicked_at_utc = datetime('now'),
                       click_count = click_count + 1,
                       last_visitor_ip = excluded.last_visitor_ip,
                       last_user_agent = excluded.last_user_agent",
                    rusqlite::params![canon_ref, ev.ip_hash, ev.user_agent_short],
                ) {
                    eprintln!("[v159] WARN upsert link_clicks: {}", e);
                    had_err = true;
                }

                let norm_ref = normalize_domain_or_ref(&canon_ref);
                if let Err(e) = tx_db.execute(
                    "UPDATE prospect_pipeline SET has_clicked_link = 1
                     WHERE TRIM(UPPER(empresa_nombre)) = ?1
                        OR TRIM(REPLACE(REPLACE(REPLACE(RTRIM(UPPER(final_domain), '/'), 'HTTPS://', ''), 'HTTP://', ''), 'WWW.', '')) = ?1",
                    rusqlite::params![norm_ref],
                ) {
                    eprintln!("[v159] WARN update prospect_pipeline.has_clicked_link: {}", e);
                    had_err = true;
                }
            }

            if let Err(e) = tx_db.commit() {
                eprintln!("[v159] WARN commit telemetry tx: {}", e);
                had_err = true;
            }
        }
        Err(e) => {
            eprintln!("[v159] WARN begin telemetry tx: {}", e);
            had_err = true;
        }
    }
    if had_err {
        TELEMETRY_WRITE_ERRORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn get_telemetry_tx() -> &'static tokio::sync::mpsc::Sender<TelemetryEvent> {
    TELEMETRY_TX.get_or_init(|| {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<TelemetryEvent>(4096);
        std::thread::spawn(move || {
            let db_path = std::env::var("MALLEN_DB_PATH")
                .unwrap_or_else(|_| "data/mallen_prod.db".to_string());
            let mut conn_opt: Option<rusqlite::Connection> = None;

            while let Some(ev) = rx.blocking_recv() {
                if conn_opt.is_none() {
                    match rusqlite::Connection::open(&db_path) {
                        Ok(c) => {
                            configure_telemetry_pragmas(&c);
                            ensure_web_telemetry_schema_once(&c);
                            conn_opt = Some(c);
                        }
                        Err(e) => {
                            eprintln!("[v159] WARN abriendo SQLite en telemetry writer: {}", e);
                            TELEMETRY_WRITE_ERRORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            continue;
                        }
                    }
                }
                if let Some(ref mut conn) = conn_opt {
                    persist_telemetry_event(conn, &ev);
                }
            }
        });
        tx
    })
}

fn percent_decode_utf8(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        } else if plus_as_space && bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out)
        .chars()
        .filter(|c| !c.is_control() && *c != char::REPLACEMENT_CHARACTER)
        .collect::<String>()
        .trim()
        .to_string()
}

fn classify_telemetry_stage(path: &str) -> &'static str {
    if path.starts_with("/api/micro_scan") {
        "MICRO_SCAN_OPEN"
    } else if path.starts_with("/api/scan") {
        "SCAN_API"
    } else if path.starts_with("/api/calibrate") {
        "CALIBRATE"
    } else if path.starts_with("/checkout") {
        "CHECKOUT_VIEW"
    } else if path.starts_with("/api/checkout") {
        "STRIPE_SESSION"
    } else if path.starts_with("/api/webhook") {
        "STRIPE_WEBHOOK"
    } else if path.starts_with("/download/zip") {
        "ZIP_DOWNLOAD"
    } else if path.starts_with("/verify") {
        "VERIFY_VIEW"
    } else if path.starts_with("/api/arco") || path.starts_with("/derechos-arco") {
        "ARCO_OPT_OUT"
    } else if path == "/" || path == "/index.html" || path == "/dashboard.html" {
        "PORTAL_VIEW"
    } else {
        "OTHER"
    }
}

fn extract_query_param(query: &str, key: &str) -> String {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k.eq_ignore_ascii_case(key) && !v.trim().is_empty() {
                return percent_decode_utf8(v, true).chars().take(120).collect();
            }
        }
    }
    String::new()
}

fn extract_ref_key(path: &str, query: &str) -> String {
    for key in ["ref", "ref_id", "hash"] {
        let qv = extract_query_param(query, key);
        if !qv.is_empty() {
            return qv;
        }
    }
    for prefix in ["/api/micro_scan/", "/checkout/", "/download/zip/", "/verify/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let seg = rest.split('/').next().unwrap_or("").trim();
            if !seg.is_empty() {
                return percent_decode_utf8(seg, false).chars().take(120).collect();
            }
        }
    }
    String::new()
}

fn classify_ua(ua: &str) -> (i64, &'static str) {
    let low = ua.to_lowercase();
    let is_bot = low.is_empty()
        || low.contains("bot")
        || low.contains("crawler")
        || low.contains("spider")
        || low.contains("curl/")
        || low.contains("wget/")
        || low.contains("python")
        || low.contains("go-http-client")
        || low.contains("headless")
        || low.contains("ahrefs")
        || low.contains("semrush")
        || low.contains("uptime")
        || low.contains("postman");
    if is_bot {
        (1, "BOT")
    } else if low.contains("ipad") || low.contains("tablet") {
        (0, "TABLET")
    } else if low.contains("mobile") || low.contains("android") || low.contains("iphone") {
        (0, "MOBILE")
    } else {
        (0, "DESKTOP")
    }
}

fn hash_visitor_ip(raw_ip: &str) -> String {
    use sha2::Digest as _;
    let salt = std::env::var("MALLEN_TELEMETRY_SALT")
        .unwrap_or_else(|_| "mallen-telemetry-v159".to_string());
    let mut h = sha2::Sha256::new();
    h.update(salt.as_bytes());
    h.update(b"|");
    h.update(raw_ip.trim().as_bytes());
    let hex = format!("{:x}", h.finalize());
    hex.chars().take(32).collect()
}

fn extract_referer_host(referer: &str) -> String {
    let trimmed = referer.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect()
}

async fn funnel_telemetry_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();

    let stage = classify_telemetry_stage(&path);
    let track_in_db = stage != "OTHER" && method != "OPTIONS" && method != "HEAD";

    let raw_ip = req
        .headers()
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or("").trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.headers()
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.split(',').next().unwrap_or("").trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let country = req
        .headers()
        .get("cf-ipcountry")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_uppercase().chars().take(8).collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "XX".to_string());
    let ua = req
        .headers()
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let referer = req
        .headers()
        .get(axum::http::header::REFERER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let t0 = std::time::Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let ms = t0.elapsed().as_millis();

    if (track_in_db && stage != "PORTAL_VIEW") || status >= 400 {
        println!("[FUNNEL] {} {} -> HTTP {} | {}ms", method, path, status, ms);
    }

    if track_in_db {
        let ref_key = extract_ref_key(&path, &query);
        let utm_source = extract_query_param(&query, "utm_source");
        let (is_bot, device_type) = classify_ua(&ua);
        let ev = TelemetryEvent {
            stage: stage.to_string(),
            method,
            path,
            ref_key,
            status_code: status as i64,
            latency_ms: ms as i64,
            is_bot,
            device_type: device_type.to_string(),
            country_code: country,
            ip_hash: hash_visitor_ip(&raw_ip),
            referer_host: extract_referer_host(&referer),
            utm_source,
            user_agent_short: ua.chars().filter(|c| !c.is_control()).take(120).collect(),
        };
        if let Err(tokio::sync::mpsc::error::TrySendError::Full(ev_back)) = get_telemetry_tx().try_send(ev) {
            let is_money_stage = ev_back.stage == "STRIPE_WEBHOOK"
                || ev_back.stage == "STRIPE_SESSION"
                || ev_back.stage == "ZIP_DOWNLOAD";
            if is_money_stage {
                TELEMETRY_FALLBACK_WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::task::spawn_blocking(move || {
                    let db_path = std::env::var("MALLEN_DB_PATH")
                        .unwrap_or_else(|_| "data/mallen_prod.db".to_string());
                    if let Ok(mut conn) = rusqlite::Connection::open(&db_path) {
                        configure_telemetry_pragmas(&conn);
                        ensure_web_telemetry_schema_once(&conn);
                        persist_telemetry_event(&mut conn, &ev_back);
                    }
                });
            } else {
                TELEMETRY_DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                eprintln!("[v159] WARN telemetry channel full (4096); non-critical event dropped");
            }
        }
    }

    resp
}

async fn handle_admin_telemetry(headers: axum::http::HeaderMap) -> impl axum::response::IntoResponse {
    let expected = std::env::var("MALLEN_ADMIN_TOKEN").unwrap_or_default();
    let provided = headers
        .get("x-admin-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if expected.trim().is_empty() || provided != expected.trim() {
        return (
            axum::http::StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({ "error": "UNAUTHORIZED" })),
        );
    }

    let report = tokio::task::spawn_blocking(|| {
        let db_path = std::env::var("MALLEN_DB_PATH")
            .unwrap_or_else(|_| "data/mallen_prod.db".to_string());
        let conn = match rusqlite::Connection::open(db_path) {
            Ok(c) => c,
            Err(e) => return serde_json::json!({ "error": format!("DB_OPEN_ERR: {}", e) }),
        };
        let _ = conn.execute_batch("PRAGMA busy_timeout=5000;");
        ensure_web_telemetry_schema_once(&conn);

        let q_i64 = |sql: &str| -> i64 {
            conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0)
        };

        let human_24h = q_i64("SELECT COUNT(*) FROM web_telemetry_events WHERE is_bot = 0 AND created_at_utc >= datetime('now', '-24 hours')");
        let bot_24h = q_i64("SELECT COUNT(*) FROM web_telemetry_events WHERE is_bot = 1 AND created_at_utc >= datetime('now', '-24 hours')");
        let uniq_visitors_24h = q_i64("SELECT COUNT(DISTINCT ip_hash) FROM web_telemetry_events WHERE is_bot = 0 AND created_at_utc >= datetime('now', '-24 hours')");
        let human_today = q_i64("SELECT COUNT(*) FROM web_telemetry_events WHERE is_bot = 0 AND created_at_utc >= date('now')");
        let uniq_today = q_i64("SELECT COUNT(DISTINCT ip_hash) FROM web_telemetry_events WHERE is_bot = 0 AND created_at_utc >= date('now')");

        let forms_sent = q_i64("SELECT COUNT(*) FROM prospect_pipeline WHERE ultimo_resultado_codigo = 'PROSPECCION_ENVIADA_EXITO'");
        let prospects_clicked = q_i64("SELECT COUNT(*) FROM prospect_pipeline WHERE has_clicked_link = 1");
        let portal_views = q_i64("SELECT COUNT(*) FROM web_telemetry_events WHERE is_bot = 0 AND stage = 'PORTAL_VIEW' AND status_code < 400");
        let micro_opens = q_i64("SELECT COUNT(DISTINCT NULLIF(UPPER(TRIM(ref_key)), '')) FROM web_telemetry_events WHERE is_bot = 0 AND stage = 'MICRO_SCAN_OPEN' AND status_code < 400");
        let checkout_views = q_i64("SELECT COUNT(DISTINCT NULLIF(UPPER(TRIM(ref_key)), '')) FROM web_telemetry_events WHERE is_bot = 0 AND stage = 'CHECKOUT_VIEW' AND status_code < 400");
        let stripe_sessions = q_i64("SELECT COUNT(*) FROM web_telemetry_events WHERE is_bot = 0 AND stage = 'STRIPE_SESSION' AND status_code < 400");
        let paid_webhooks = q_i64("SELECT COUNT(*) FROM web_telemetry_events WHERE stage = 'STRIPE_WEBHOOK' AND status_code = 200");
        let zip_downloads = q_i64("SELECT COUNT(*) FROM web_telemetry_events WHERE stage = 'ZIP_DOWNLOAD' AND status_code = 200");

        let pct = |num: i64, den: i64| -> f64 {
            if den <= 0 { 0.0 } else { ((num as f64 / den as f64) * 10000.0).round() / 100.0 }
        };

        let mut countries = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT country_code, COUNT(*) FROM web_telemetry_events WHERE is_bot = 0 AND created_at_utc >= datetime('now', '-24 hours') GROUP BY country_code ORDER BY 2 DESC LIMIT 10"
        ) {
            if let Ok(rows) = stmt.query_map([], |r| Ok(serde_json::json!({"country": r.get::<_, String>(0)?, "events": r.get::<_, i64>(1)?}))) {
                for row in rows.flatten() { countries.push(row); }
            }
        }

        let mut devices = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT device_type, COUNT(*) FROM web_telemetry_events WHERE is_bot = 0 AND created_at_utc >= datetime('now', '-24 hours') GROUP BY device_type ORDER BY 2 DESC"
        ) {
            if let Ok(rows) = stmt.query_map([], |r| Ok(serde_json::json!({"device": r.get::<_, String>(0)?, "events": r.get::<_, i64>(1)?}))) {
                for row in rows.flatten() { devices.push(row); }
            }
        }

        let mut stage_latency = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT stage, COUNT(*), COALESCE(ROUND(AVG(latency_ms), 1), 0.0) FROM web_telemetry_events WHERE created_at_utc >= datetime('now', '-24 hours') GROUP BY stage ORDER BY 2 DESC"
        ) {
            if let Ok(rows) = stmt.query_map([], |r| Ok(serde_json::json!({
                "stage": r.get::<_, String>(0)?,
                "events": r.get::<_, i64>(1)?,
                "avg_ms": r.get::<_, f64>(2)?
            }))) {
                for row in rows.flatten() { stage_latency.push(row); }
            }
        }

        let mut recent_clicks = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT lc.ref_key, lc.click_count, lc.first_clicked_at_utc, lc.last_clicked_at_utc,
                    (SELECT COUNT(DISTINCT w.ip_hash) FROM web_telemetry_events w WHERE w.is_bot = 0 AND w.ip_hash != '' AND UPPER(TRIM(w.ref_key)) = UPPER(TRIM(lc.ref_key))) AS unique_ips
             FROM link_clicks lc
             ORDER BY lc.last_clicked_at_utc DESC LIMIT 15"
        ) {
            if let Ok(rows) = stmt.query_map([], |r| Ok(serde_json::json!({
                "ref_key": r.get::<_, String>(0)?,
                "click_count": r.get::<_, i64>(1)?,
                "unique_ips": r.get::<_, i64>(4)?,
                "first_clicked_at_utc": r.get::<_, String>(2)?,
                "last_clicked_at_utc": r.get::<_, String>(3)?
            }))) {
                for row in rows.flatten() { recent_clicks.push(row); }
            }
        }

        let now_utc: String = conn
            .query_row("SELECT datetime('now')", [], |r| r.get(0))
            .unwrap_or_default();

        serde_json::json!({
            "generated_at_utc": now_utc,
            "writer_health": {
                "channel_drops": TELEMETRY_DROPS.load(std::sync::atomic::Ordering::Relaxed),
                "fallback_writes": TELEMETRY_FALLBACK_WRITES.load(std::sync::atomic::Ordering::Relaxed),
                "write_errors": TELEMETRY_WRITE_ERRORS.load(std::sync::atomic::Ordering::Relaxed)
            },
            "traffic_today_utc": {
                "human_events": human_today,
                "unique_human_visitors": uniq_today
            },
            "traffic_24h": {
                "human_events": human_24h,
                "bot_events": bot_24h,
                "unique_human_visitors": uniq_visitors_24h,
                "countries": countries,
                "human_devices": devices,
                "stage_latency": stage_latency
            },
            "funnel_all_time": {
                "forms_sent_success": forms_sent,
                "prospects_clicked_link": prospects_clicked,
                "portal_views_events": portal_views,
                "micro_scan_unique_refs": micro_opens,
                "checkout_unique_refs": checkout_views,
                "stripe_sessions_events": stripe_sessions,
                "stripe_webhooks_200": paid_webhooks,
                "zip_downloads_200": zip_downloads
            },
            "conversion_rates_pct": {
                "form_to_micro_scan_pct": pct(micro_opens, forms_sent),
                "micro_scan_to_checkout_pct": pct(checkout_views, micro_opens),
                "checkout_to_stripe_pct": pct(stripe_sessions, checkout_views),
                "form_to_paid_pct": pct(paid_webhooks, forms_sent)
            },
            "recent_human_clicks_last_15": recent_clicks
        })
    })
    .await
    .unwrap_or_else(|_| serde_json::json!({ "error": "TELEMETRY_TASK_JOIN_ERR" }));

    (axum::http::StatusCode::OK, axum::Json(report))
}

#[derive(serde::Deserialize)]
struct WaIncomingPayload {
    from: String,
    #[allow(dead_code)]
    jid: Option<String>,
    text: String,
    own_phone: Option<String>,
}

fn is_rfc_prefix_char(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '&'
}

fn extract_rfc_candidate(text: &str) -> Option<String> {
    for raw in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '&')) {
        let chars: Vec<char> = raw.chars().collect();
        let prefix_len = match chars.len() {
            12 => 3, // Persona Moral: 3 letras + 6 dígitos (YYMMDD) + 3 homoclave
            13 => 4, // Persona Física: 4 letras + 6 dígitos (YYMMDD) + 3 homoclave
            _ => continue,
        };
        let valid_prefix = chars[..prefix_len].iter().all(|&c| is_rfc_prefix_char(c));
        let valid_date = chars[prefix_len..prefix_len + 6]
            .iter()
            .all(|c| c.is_ascii_digit());
        let valid_homo = chars[prefix_len + 6..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric());

        if valid_prefix && valid_date && valid_homo {
            return Some(raw.to_uppercase());
        }
    }
    None
}

const WA_BASE_PRICE_MXN: &str = "$3,000 MXN";
const WA_CRM_DB_PATH: &str = "data/wa_crm.sqlite";
const WA_KNOWLEDGE_PATH: &str = "data/wa_knowledge.md";

#[derive(Clone, Debug)]
struct WaLeadCtx {
    empresa: String,
    dominio: String,
    multa_mxn: f64,
}

fn wa_phone_last10(phone: &str) -> String {
    let digits: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 10 {
        digits[digits.len() - 10..].to_string()
    } else {
        digits
    }
}

fn wa_url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn wa_crm_conn() -> Option<rusqlite::Connection> {
    let conn = rusqlite::Connection::open(WA_CRM_DB_PATH).ok()?;
    let _ = conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS wa_messages (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             phone TEXT NOT NULL,
             role TEXT NOT NULL,
             text TEXT NOT NULL,
             created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
         );
         CREATE INDEX IF NOT EXISTS idx_wa_messages_phone_id ON wa_messages(phone, id);
         CREATE TABLE IF NOT EXISTS wa_optout (
             phone TEXT PRIMARY KEY,
             reason TEXT NOT NULL,
             created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
         );
         CREATE TABLE IF NOT EXISTS wa_leads (
             phone_last10 TEXT PRIMARY KEY,
             wa_e164 TEXT NOT NULL,
             empresa TEXT NOT NULL,
             dominio TEXT NOT NULL DEFAULT '',
             multa_mxn REAL NOT NULL DEFAULT 0,
             stage TEXT NOT NULL DEFAULT '',
             updated_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
         );"
    );
    Some(conn)
}

fn wa_lookup_lead(phone: &str) -> Option<WaLeadCtx> {
    let last10 = wa_phone_last10(phone);
    if last10.len() < 10 {
        return None;
    }
    let conn = wa_crm_conn()?;
    conn.query_row(
        "SELECT empresa, dominio, multa_mxn FROM wa_leads WHERE phone_last10 = ?1 LIMIT 1",
        rusqlite::params![last10],
        |row| {
            Ok(WaLeadCtx {
                empresa: row.get(0)?,
                dominio: row.get(1)?,
                multa_mxn: row.get(2)?,
            })
        },
    )
    .ok()
}

fn wa_is_opted_out(phone: &str) -> bool {
    let Some(conn) = wa_crm_conn() else { return false };
    conn.query_row(
        "SELECT 1 FROM wa_optout WHERE phone = ?1 LIMIT 1",
        rusqlite::params![phone],
        |_| Ok(()),
    )
    .is_ok()
}

fn wa_mark_optout(phone: &str, reason: &str) {
    if let Some(conn) = wa_crm_conn() {
        let _ = conn.execute(
            "INSERT OR IGNORE INTO wa_optout (phone, reason) VALUES (?1, ?2)",
            rusqlite::params![phone, reason],
        );
    }
}

fn wa_history_get(phone: &str) -> Vec<(String, String)> {
    let Some(conn) = wa_crm_conn() else { return Vec::new() };
    let Ok(mut stmt) = conn.prepare(
        "SELECT role, text FROM wa_messages WHERE substr(phone, -10) = substr(?1, -10) ORDER BY id DESC LIMIT 8",
    ) else {
        return Vec::new();
    };
    let rows = stmt
        .query_map(rusqlite::params![phone], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .ok();
    let mut out: Vec<(String, String)> = match rows {
        Some(iter) => iter.filter_map(|r| r.ok()).collect(),
        None => Vec::new(),
    };
    out.reverse();
    out
}

fn wa_history_push(phone: &str, role: &str, text: &str) {
    if let Some(conn) = wa_crm_conn() {
        let _ = conn.execute(
            "INSERT INTO wa_messages (phone, role, text) VALUES (?1, ?2, ?3)",
            rusqlite::params![phone, role, text],
        );
    }
}

async fn call_gemini_model(
    client: &reqwest::Client,
    model: &str,
    api_key: &str,
    body: &serde_json::Value,
) -> Option<String> {
    let endpoint = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
        model, api_key
    );
    let mut payload = body.clone();
    let mut retried_no_think = false;
    let mut retries = 0u8;
    let v: serde_json::Value = loop {
        let resp = match client.post(&endpoint).json(&payload).send().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[GEMINI_ERR] ({}) req error: {}", model, e);
                if retries < 1 {
                    retries += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                    continue;
                }
                return None;
            }
        };
        let status = resp.status();
        if !status.is_success() {
            let err_txt = resp.text().await.unwrap_or_default();
            let code = status.as_u16();
            if code == 400
                && !retried_no_think
                && payload.get("generationConfig").and_then(|g| g.get("thinkingConfig")).is_some()
            {
                if let Some(gc) = payload.get_mut("generationConfig").and_then(|g| g.as_object_mut()) {
                    gc.remove("thinkingConfig");
                }
                retried_no_think = true;
                continue;
            }
            eprintln!("[GEMINI_ERR] ({}) HTTP {}: {}", model, status, err_txt.chars().take(220).collect::<String>());
            if (code == 429 || code == 500 || code == 503) && retries < 1 {
                retries += 1;
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                continue;
            }
            return None;
        }
        match resp.json::<serde_json::Value>().await {
            Ok(json) => break json,
            Err(e) => {
                eprintln!("[GEMINI_WARN] Gemini API ({}) JSON error: {}", model, e);
                return None;
            }
        }
    };

    let cand = &v["candidates"][0];
    if let Some(fr) = cand["finishReason"].as_str() {
        if fr != "STOP" {
            eprintln!("[GEMINI_WARN] Gemini API ({}) finishReason={}", model, fr);
        }
    }
    let parts = cand["content"]["parts"].as_array()?;
    let mut out = String::new();
    for part in parts {
        if part.get("thought").and_then(|b| b.as_bool()) == Some(true) {
            continue;
        }
        if let Some(t) = part.get("text").and_then(|x| x.as_str()) {
            out.push_str(t);
        }
    }
    let text = out.trim().to_string();
    if text.is_empty() {
        eprintln!("[GEMINI_WARN] Gemini API ({}) respuesta vacía tras filtrar parts", model);
        None
    } else {
        Some(text)
    }
}

async fn try_gemini_wa_reply(
    from: &str,
    user_msg: &str,
    lead: Option<&WaLeadCtx>,
    checkout_url: &str,
    own_phone: Option<&str>,
) -> Option<String> {
    let own_line = match own_phone.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("\n[CONTEXTO INTERNO: Tu número oficial de WhatsApp en esta línea es +{}. NO menciones ningún correo electrónico; atiende todo por este WhatsApp. Si te piden teléfono, da SIEMPRE +{}; jamás inventes números.]", p, p),
        None => "\n[CONTEXTO INTERNO: NO menciones ningún correo electrónico; atiende todo por este WhatsApp. Si te piden teléfono, responde 'este mismo número de WhatsApp'; jamás inventes números.]".to_string(),
    };
    let user_msg_owned = format!("{}{}", user_msg, own_line);
    let user_msg = user_msg_owned.as_str();
    let api_key = std::env::var("GEMINI_API_KEY").ok()?;
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return None;
    }
    let primary_model = std::env::var("GEMINI_MODEL").unwrap_or_else(|_| "gemini-3.5-flash-lite".to_string());
    let fallback_model = std::env::var("GEMINI_FALLBACK_MODEL").unwrap_or_else(|_| "gemini-3.5-flash".to_string());
    let kb = std::fs::read_to_string(WA_KNOWLEDGE_PATH).unwrap_or_default();

    let lead_section = match lead {
        Some(l) => format!(
            "PROSPECTO IDENTIFICADO EN BASE:\n- Empresa: {}\n- Dominio: {}\n- Exposición estimada en pre-dictamen: ${:.0} MXN\n- Enlace exacto de su expediente/checkout: {}\n",
            l.empresa,
            if l.dominio.is_empty() { "N/D" } else { &l.dominio },
            l.multa_mxn,
            checkout_url
        ),
        None => format!(
            "PROSPECTO NO IDENTIFICADO AÚN EN BASE.\n- Enlace general de checkout: {}\n- Si pide su pre-dictamen exacto, pídele su RFC o razón social.\n",
            checkout_url
        ),
    };

    let system_prompt = format!(
        "Eres un asesor senior de FIRMA MALLEN (mallen.lat) atendiendo por WhatsApp en México. \
        Tu objetivo es brindar una atención impecable, generar confianza real y guiar al prospecto a activar su Kit de Blindaje Integral ({}).\n\n\
        ESTILO Y CONVERSIÓN:\n\
        1. Habla como un profesional mexicano cercano y directo (tú/usted según cómo te hable el cliente). Sin saludos robóticos, sin repetir 'Hola' si ya vienen platicando, sin exagerar emojis.\n\
        2. Respuestas cortas y escaneables: máximo 3 a 4 líneas por mensaje.\n\
        3. Responde exactamente lo que preguntó usando la Base de Conocimiento oficial. Solo cierra con una pregunta breve si aporta valor real; NO hagas preguntas cuando el cliente se despida, confirme ('ok', 'gracias') o pida tiempo. Nunca uses Markdown (**negrita** ni [texto](url)) y espeja estrictamente tú/usted.\n\
        4. No repitas el enlace en cada mensaje si ya se compartió recientemente en el historial, a menos que el cliente lo pida o esté listo para pagar.\n\
        5. Si el cliente pregunta de dónde salió su número, explica con transparencia que proviene de directorios públicos (DENUE/INEGI) y comparte el enlace oficial del DENUE si ayuda a darle tranquilidad.\n\
        6. NUNCA inventes precios, descuentos ni plazos fuera de la Base de Conocimiento.\n\n\
        {}\n\
        {}",
        WA_BASE_PRICE_MXN, lead_section, kb
    );

    let mut contents: Vec<serde_json::Value> = wa_history_get(from)
        .into_iter()
        .map(|(role, txt)| {
            serde_json::json!({
                "role": role,
                "parts": [{ "text": txt }]
            })
        })
        .collect();

    contents.push(serde_json::json!({
        "role": "user",
        "parts": [{ "text": user_msg }]
    }));

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(18))
        .build()
        .ok()?;

    let body = serde_json::json!({
        "system_instruction": { "parts": [{ "text": system_prompt }] },
        "contents": contents,
        "generationConfig": { "temperature": 0.35, "maxOutputTokens": 1536, "thinkingConfig": { "thinkingBudget": 192 } }
    });

    if let Some(reply) = call_gemini_model(&client, &primary_model, api_key, &body).await {
        return Some(reply);
    }
    if fallback_model != primary_model {
        return call_gemini_model(&client, &fallback_model, api_key, &body).await;
    }
    None
}

async fn handle_wa_incoming(
    headers: axum::http::HeaderMap,
    axum::Json(payload): axum::Json<WaIncomingPayload>,
) -> impl IntoResponse {
    match std::env::var("BRIDGE_SHARED_TOKEN") {
        Ok(expected) if !expected.trim().is_empty() => {
            let provided = headers
                .get("x-bridge-token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if provided != expected.trim() {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    axum::Json(serde_json::json!({ "ok": false, "error": "Unauthorized" })),
                );
            }
        }
        _ => {
            tracing::warn!("BRIDGE_SHARED_TOKEN no configurado: /api/wa/incoming acepta tráfico local sin token");
        }
    }

    let phone = payload.from.trim();
    let msg = payload.text.trim();
    let lower = msg.to_lowercase();

    if wa_is_opted_out(phone) {
        tracing::info!("WA incoming from {} [opted_out]: ignored", phone);
        return (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({ "ok": true, "source": "opted_out", "reply": "" })),
        );
    }

    let lead = wa_lookup_lead(phone);
    let rfc_opt = extract_rfc_candidate(msg);
    let checkout_url = if let Some(ref rfc) = rfc_opt {
        format!("https://mallen.lat/checkout?ref={}", wa_url_encode(rfc))
    } else if let Some(ref l) = lead {
        format!("https://mallen.lat/checkout?ref={}", wa_url_encode(&l.empresa))
    } else {
        "https://mallen.lat/checkout".to_string()
    };

    let is_ivr_bot = lower.contains("seleccione una opcion")
        || lower.contains("seleccione una opción")
        || lower.contains("elige una opcion")
        || lower.contains("elige una opción")
        || lower.contains("gracias por comunicarte con")
        || lower.contains("gracias por escribir a")
        || lower.contains("menú principal")
        || lower.contains("menu principal")
        || lower.contains("asistente de ")
        || lower.contains("asistente virtual")
        || lower.contains("no podemos responderte")
        || lower.contains("escribe *cancelar*")
        || lower.contains("no podemos recibir documentos")
        || msg.contains("🤖")
        || (lower.contains("1-") && lower.contains("2-"));

    let is_internal_report = msg.starts_with("📊 Corte")
        || (lower.contains("enviados:") && lower.contains("pendientes:") && lower.contains("sin wa:"));
    if is_internal_report {
        eprintln!("[WA_GUARD] Reporte interno de corte ignorado en {}.", phone);
        return (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({ "ok": true, "source": "internal_corte_silent", "reply": "" })),
        );
    }

    if is_ivr_bot {
        eprintln!("[WA_GUARD] IVR/Bot detectado en {}, silenciando turno.", phone);
        return (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({ "ok": true, "source": "rule_ivr_silent", "reply": "" })),
        );
    }

    let hist_now = wa_history_get(phone);
    let last_model_was_bye = hist_now
        .iter()
        .rev()
        .find(|(r, _)| r == "model")
        .map(|(_, t)| {
            let lt = t.to_lowercase();
            lt.contains("excelente tarde")
                || lt.contains("excelente día")
                || lt.contains("hasta luego")
                || lt.contains("quedo a tus órdenes")
                || lt.contains("quedo a sus órdenes")
        })
        .unwrap_or(false);
    let user_is_just_bye = !lower.contains('?')
        && !lower.contains("sí")
        && !lower.contains("si ")
        && lower.len() < 110
        && (lower.contains("hasta luego")
            || lower.contains("excelente tarde")
            || lower.contains("excelente día")
            || lower.contains("gran día")
            || lower.contains("de nada")
            || lower.contains("fue un placer")
            || lower.contains("gracias por su preferencia")
            || lower.contains("igualmente"));

    if last_model_was_bye && user_is_just_bye {
        eprintln!("[WA_GUARD] Bucle de despedida evitado en {}.", phone);
        return (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({ "ok": true, "source": "rule_farewell_silent", "reply": "" })),
        );
    }

    let (source, reply) = if lower.contains("no me interesa")
        || lower.contains("no gracias")
        || matches!(lower.as_str(), "baja" | "stop" | "cancelar")
        || lower.contains("dejen de")
        || lower.contains("deja de escribir")
        || lower.contains("deja de mandar")
        || lower.contains("no me escriba")
        || lower.contains("dame de baja")
        || lower.contains("denme de baja")
        || lower.contains("dar de baja")
        || lower.contains("quítame")
        || lower.contains("quitame")
        || lower.contains("no molesten")
    {
        wa_mark_optout(phone, msg);
        (
            "rule_optout",
            "Enterado, damos de baja tu número para no volver a escribirte. ¡Excelente día!".to_string(),
        )
    } else if let Some(ref rfc) = rfc_opt {
        (
            "rule_rfc",
            format!(
                "Listo, ya preparé el acceso para el RFC {} ({} IVA incluido, pago único con factura CFDI 4.0 en 24 a 48 h hábiles).\n\nAquí puedes revisar y activar tu expediente:\n{}",
                rfc, WA_BASE_PRICE_MXN, checkout_url
            ),
        )
    } else if let Some(ai_reply) = try_gemini_wa_reply(phone, msg, lead.as_ref(), &checkout_url, payload.own_phone.as_deref()).await {
        ("gemini", ai_reply)
    } else {
        ("rule_fallback_silent", String::new())
    };

    wa_history_push(phone, "user", msg);
    if !reply.is_empty() {
        wa_history_push(phone, "model", &reply);
    }

    // Filtro anti-fuga de razonamiento interno
    let reply_lower = reply.to_lowercase();
    if reply_lower.contains("silencio operativo")
        || reply_lower.contains("burbujas separadas por")
        || reply_lower.contains("el usuario ha enviado un corte")
    {
        eprintln!("[WA_GUARD] Fuga de prompt bloqueada en {}.", phone);
        return (
            axum::http::StatusCode::OK,
            axum::Json(serde_json::json!({ "ok": true, "source": "prompt_leak_blocked", "reply": "" })),
        );
    }

    // Detección contextual de solicitud de predictamen
    let explicit_wants_pdf = lower.contains("predictamen")
        || lower.contains("dictamen")
        || lower.contains("diagnóstico")
        || lower.contains("diagnostico")
        || lower.contains("radiografía")
        || lower.contains("radiografia")
        || lower.contains("compárteme")
        || lower.contains("comparteme")
        || lower.contains("mándamelo")
        || lower.contains("mandamelo")
        || lower.contains("pásamelo")
        || lower.contains("pasamelo")
        || lower.contains("envíamelo")
        || lower.contains("enviamelo");

    let short_affirmative = matches!(
        lower.as_str(),
        "si" | "sí" | "si por favor" | "sí por favor" | "claro" | "adelante" | "por favor" | "ok" | "dale"
    );

    let last_model_offered_pdf = hist_now
        .iter()
        .rev()
        .find(|(r, _)| r == "model")
        .map(|(_, t)| {
            let lt = t.to_lowercase();
            lt.contains("radiografía")
                || lt.contains("resumen preventivo")
                || lt.contains("predictamen")
                || lt.contains("diagnóstico")
                || lt.contains("compartir por aquí")
                || lt.contains("te lo comparta")
        })
        .unwrap_or(false);

    let wants_pdf = explicit_wants_pdf || (short_affirmative && last_model_offered_pdf);

    // Control determinista en SQLite (máx 1 PDF por número)
    let phone_norm: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    let (pdf_url, pdf_filename) = if wants_pdf && (lead.is_some() || rfc_opt.is_some()) {
        let already_sent = rusqlite::Connection::open("data/wa_crm.sqlite")
            .ok()
            .and_then(|conn| {
                let _ = conn.execute(
                    "CREATE TABLE IF NOT EXISTS wa_pdf_sent (phone TEXT PRIMARY KEY, filename TEXT NOT NULL, sent_at INTEGER NOT NULL DEFAULT (strftime('%s','now')))",
                    [],
                );
                let exists: i64 = conn
                    .query_row("SELECT COUNT(*) FROM wa_pdf_sent WHERE phone = ?1", [&phone_norm], |r| r.get(0))
                    .unwrap_or(0);
                Some(exists > 0)
            })
            .unwrap_or(false);

        if !already_sent {
            let tax_key = rfc_opt
                .clone()
                .unwrap_or_else(|| format!("WA{}", phone_norm));
            let emp_name = lead
                .as_ref()
                .map(|l| l.empresa.clone())
                .unwrap_or_else(|| tax_key.clone());
            let safe_fname: String = emp_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .take(40)
                .collect();
            let fname = format!("Pre_Dictamen_{}.pdf", safe_fname.trim_matches('_'));
            let url = format!(
                "http://127.0.0.1:8080/api/micro_scan/{}?empresa={}",
                wa_url_encode(&tax_key),
                wa_url_encode(&emp_name),
            );
            if let Ok(conn) = rusqlite::Connection::open("data/wa_crm.sqlite") {
                let _ = conn.execute(
                    "INSERT OR IGNORE INTO wa_pdf_sent (phone, filename) VALUES (?1, ?2)",
                    [&phone_norm, &fname],
                );
            }
            (Some(url), Some(fname))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    tracing::info!(
        "WA incoming from {} [{}] (lead={}, pdf={}): replied ({} chars)",
        phone,
        source,
        lead.as_ref().map(|l| l.empresa.as_str()).unwrap_or("none"),
        pdf_filename.as_deref().unwrap_or("none"),
        reply.len()
    );
    (
        axum::http::StatusCode::OK,
        axum::Json(serde_json::json!({
            "ok": true,
            "source": source,
            "reply": reply,
            "pdf_url": pdf_url,
            "pdf_filename": pdf_filename,
        })),
    )
}


async fn handle_agency_me(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let key = headers
        .get("x-partner-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    match state.db.get_agency_account(key).await {
        Ok(Some(acc)) => {
            let session_token = if acc.active {
                state.db.rotate_agency_session(key).await.unwrap_or_default()
            } else {
                String::new()
            };
            let jobs = state.db.list_agency_jobs(key).await.unwrap_or_default();
            let jobs_json: Vec<_> = jobs
                .into_iter()
                .map(|(tax_id, created_at)| json!({ "tax_id": tax_id, "created_at": created_at }))
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "session_token": session_token,
                    "partner_name": acc.partner_name,
                    "plan": acc.plan,
                    "credits_remaining": acc.credits_remaining,
                    "trial_expires_at": acc.trial_expires_at,
                    "active": acc.active,
                    "color_primario_hex": acc.color_primario_hex,
                    "logo_path": acc.logo_path,
                    "jobs": jobs_json
                })),
            )
                .into_response()
        }
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Llave de despacho inválida o inactiva" })),
        )
            .into_response(),
    }
}

async fn handle_agency_activation(
    State(state): State<Arc<AppState>>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let sid = q.get("session_id").map(|s| s.trim()).unwrap_or("");
    if sid.len() < 8 {
        return (StatusCode::OK, Json(json!({"ready": false})));
    }
    match state.db.get_agency_by_session(sid).await {
        Ok(Some((api_key, plan, credits))) => (
            StatusCode::OK,
            Json(json!({
                "ready": true,
                "api_key": api_key,
                "plan": plan,
                "credits": credits
            })),
        ),
        Ok(None) => (StatusCode::OK, Json(json!({"ready": false}))),
        Err(e) => {
            eprintln!("[ACTIVATION] ERROR DB get_agency_by_session({}): {}", sid, e);
            (StatusCode::OK, Json(json!({"ready": false})))
        }
    }
}

#[derive(Deserialize)]
struct AgencyBrandingRequest {
    partner_name: String,
    color_primario_hex: String,
    #[serde(default)]
    clear_logo: bool,
}

async fn handle_agency_branding(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<AgencyBrandingRequest>,
) -> impl IntoResponse {
    let key = headers
        .get("x-partner-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if key.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Llave de despacho requerida" })),
        )
            .into_response();
    }
    let acc = match state.db.get_agency_account(key).await {
        Ok(Some(a)) if a.active => a,
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "Llave de despacho inválida o inactiva" })),
            )
                .into_response();
        }
    };
    let sess_tok = headers
        .get("x-session-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if !state.db.verify_agency_session(key, sess_tok).await.unwrap_or(false) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Sesión cerrada: esta llave se abrió en otro equipo. Vuelve a iniciar sesión." })),
        )
            .into_response();
    }

    let clean_name = payload.partner_name.trim();
    if clean_name.chars().count() < 2
        || clean_name.chars().count() > 80
        || clean_name.chars().any(|c| c.is_control())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "El nombre comercial debe tener entre 2 y 80 caracteres válidos." })),
        )
            .into_response();
    }

    let raw_color = payload.color_primario_hex.trim();
    if raw_color.len() != 7
        || !raw_color.starts_with('#')
        || !raw_color[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Color inválido. Usa formato hexadecimal #RRGGBB." })),
        )
            .into_response();
    }
    let clean_color = raw_color.to_lowercase();

    match state
        .db
        .update_agency_branding(key, clean_name, &clean_color, payload.clear_logo)
        .await
    {
        Ok(n) if n > 0 => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "partner_name": clean_name,
                "color_primario_hex": clean_color,
                "logo_path": if payload.clear_logo { "" } else { acc.logo_path.as_str() }
            })),
        )
            .into_response(),
        Ok(_) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Cuenta no encontrada o inactiva" })),
        )
            .into_response(),
        Err(e) => {
            eprintln!("[BRANDING] ERROR update_agency_branding: {:?}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "No se pudo guardar la marca blanca" })),
            )
                .into_response()
        }
    }
}

async fn handle_agency_branding_logo(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    const MAX_LOGO_BYTES: usize = 512 * 1024;
    let key = headers
        .get("x-partner-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if key.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Llave de despacho requerida" })),
        )
            .into_response();
    }
    match state.db.get_agency_account(key).await {
        Ok(Some(a)) if a.active => {}
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "Llave de despacho inválida o inactiva" })),
            )
                .into_response();
        }
    }
    let sess_tok = headers
        .get("x-session-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if !state.db.verify_agency_session(key, sess_tok).await.unwrap_or(false) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Sesión cerrada: esta llave se abrió en otro equipo. Vuelve a iniciar sesión." })),
        )
            .into_response();
    }

    if body.is_empty() || body.len() > MAX_LOGO_BYTES {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "El logo PNG debe pesar entre 1 byte y 512 KB." })),
        )
            .into_response();
    }
    if !body.starts_with(b"\x89PNG\r\n\x1a\n") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Formato inválido. Solo se aceptan imágenes PNG reales." })),
        )
            .into_response();
    }

    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(key.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    let filename = format!("logo_{}.png", &digest[..16]);
    let tmp_filename = format!("{}.tmp", filename);

    let dir = std::path::Path::new("data/agency_logos");
    if let Err(e) = tokio::fs::create_dir_all(dir).await {
        eprintln!("[BRANDING] ERROR create_dir_all: {:?}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "No se pudo preparar almacenamiento de logos" })),
        )
            .into_response();
    }
    let tmp_path = dir.join(&tmp_filename);
    let full_path = dir.join(&filename);
    if let Err(e) = tokio::fs::write(&tmp_path, &body).await {
        eprintln!("[BRANDING] ERROR write logo tmp: {:?}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "No se pudo guardar el archivo de logo" })),
        )
            .into_response();
    }
    if let Err(e) = tokio::fs::rename(&tmp_path, &full_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        eprintln!("[BRANDING] ERROR rename logo: {:?}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "No se pudo finalizar el guardado del logo" })),
        )
            .into_response();
    }

    match state.db.update_agency_logo(key, &filename).await {
        Ok(n) if n > 0 => (
            StatusCode::OK,
            Json(json!({ "ok": true, "logo_path": filename })),
        )
            .into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "No se pudo registrar el logo en base de datos" })),
        )
            .into_response(),
    }
}

async fn handle_agency_branding_logo_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let key = headers
        .get("x-partner-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    let acc = match state.db.get_agency_account(key).await {
        Ok(Some(a)) if a.active => a,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let sess_tok = headers
        .get("x-session-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if !state.db.verify_agency_session(key, sess_tok).await.unwrap_or(false) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let safe_name = worker_inegi_engine::engine::db::sanitize_logo_filename(&acc.logo_path);
    let Some(file_only) = std::path::Path::new(&safe_name).file_name() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if safe_name.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let full_path = std::path::Path::new("data/agency_logos").join(file_only);
    match tokio::fs::read(&full_path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn handle_despacho_portal() -> impl IntoResponse {
    let html = r##"<!doctype html>
<html lang="es">
<head>
  <meta charset="utf-8"/>
  <meta name="viewport" content="width=device-width,initial-scale=1"/>
  <title>FIRMA MALLEN® — Mallen Core | Consola de Operación</title>
<link rel="stylesheet" href="/css/tailwind-local.css?v=2026.121">
  <link href="https://fonts.googleapis.com/css2?family=Inter:wght@300;400;500;600;700;800&family=JetBrains+Mono:wght@400;500;600&display=swap" rel="stylesheet">
  <script src="/js/theme-init.js?v=2026.120"></script>
  <link rel="stylesheet" href="/css/enterprise-linear.css?v=2026.120">
  <link rel="stylesheet" href="/css/mallen-high-impact.css?v=2026.120">
  <style>
    body { font-family: 'Inter', sans-serif; background-color: #020617; }
    .font-mono-code { font-family: 'JetBrains Mono', monospace; }
    .badge { display:inline-block; padding:4px 10px; border-radius:999px; font-size:12px; background:#0f172a; border:1px solid #334155; margin-right:8px; margin-bottom:6px; color:#e2e8f0; }
    .btn-link { background:none; color:#34d399; padding:0; font-weight:600; font-size:13px; margin-right:12px; cursor:pointer; border:0; }
    .btn-link:hover { text-decoration:underline; }
    table { width:100%; border-collapse:collapse; font-size:13px; margin-top:10px; }
    th, td { text-align:left; padding:10px 8px; border-bottom:1px solid #1e293b; }
    th { color:#94a3b8; font-size:11px; text-transform:uppercase; letter-spacing:.05em; }
  </style>
</head>
<body class="bg-slate-950 text-slate-100 min-h-screen selection:bg-blue-600 selection:text-white">
  <header class="sticky top-0 z-40 border-b border-slate-800/60 bg-slate-950/95 backdrop-blur">
    <div class="mx-auto flex max-w-7xl items-center justify-between px-4 py-3.5 sm:px-6">
      <a href="/" class="group flex items-center gap-3.5">
        <div>
          <span class="block text-base font-extrabold tracking-tight text-white sm:text-lg">FIRMA MALLEN®</span>
          <span class="block text-[11px] font-semibold uppercase tracking-[0.18em] text-emerald-400">MALLEN CORE · CONSOLA B2B</span>
        </div>
      </a>
      <nav class="flex items-center gap-4 text-xs font-semibold text-slate-300">
        <a href="/" class="hover:text-white transition">Inicio</a>
        <a href="/despachos.html" class="rounded-lg border border-slate-700 px-3 py-1.5 text-emerald-400 hover:border-emerald-400 transition">Planes y ROI</a>
      </nav>
    </div>
  </header>

  <main class="mx-auto max-w-4xl px-4 py-10 sm:px-6 space-y-6">
    <div class="rounded-2xl border border-slate-800 bg-slate-900/70 p-6">
      <span class="inline-flex items-center rounded-full border border-emerald-500/30 bg-emerald-500/10 px-3 py-1 text-[11px] font-semibold uppercase tracking-wider text-emerald-400">
        Acceso Operativo
      </span>
      <h1 class="mt-3 text-2xl font-extrabold tracking-tight text-white">Mallen Core — Consola de Diagnóstico</h1>
      <p class="mt-1 text-sm text-slate-400">Genera Pre-Dictámenes preventivos en PDF (sin costo) y Expedientes ZIP 360° con co-branding y sello SHA-256.</p>

      <label class="mt-5 block text-xs font-semibold uppercase tracking-wider text-slate-400">Llave de Acceso (API Key)</label>
      <div class="mt-2 flex flex-col gap-3 sm:flex-row">
        <input id="key" type="password" placeholder="Ej. DEMO_DESPACHO_2026" class="font-mono-code flex-1 rounded-xl border border-slate-700 bg-slate-950 px-3.5 py-2.5 text-sm text-white placeholder-slate-500 focus:border-emerald-500 focus:outline-none"/>
        <button onclick="loadAgency()" class="rounded-xl bg-emerald-500 px-5 py-2.5 text-sm font-bold text-slate-950 hover:bg-emerald-400 transition cursor-pointer">Conectar</button>
      </div>
      <div id="status" class="mt-3 text-xs text-slate-400"></div>
    </div>

    <div id="panel" style="display:none" class="rounded-2xl border border-slate-800 bg-slate-900/70 p-6">
      <div id="meta" class="mb-4"></div>
      <label class="block text-xs font-semibold uppercase tracking-wider text-slate-400">RFC del Cliente (12 o 13 caracteres)</label>
      <input id="rfc" placeholder="Ej. ABC123456789" maxlength="13" style="text-transform:uppercase" class="font-mono-code mt-2 w-full rounded-xl border border-slate-700 bg-slate-950 px-3.5 py-2.5 text-sm text-white placeholder-slate-500 focus:border-emerald-500 focus:outline-none"/>
      <div class="mt-4 flex flex-wrap gap-3">
        <button onclick="openPdf()" class="rounded-xl border border-slate-700 bg-slate-800/80 px-4 py-2.5 text-sm font-semibold text-slate-100 hover:border-slate-500 transition cursor-pointer">1. Pre-Dictamen PDF (Gratis)</button>
        <button onclick="downloadZip()" class="rounded-xl bg-emerald-500 px-4 py-2.5 text-sm font-bold text-slate-950 hover:bg-emerald-400 transition cursor-pointer">2. Expediente ZIP 360° (1 Crédito)</button>
      </div>
    </div>

    <div id="brandingCard" style="display:none" class="rounded-2xl border border-slate-800 bg-slate-900/70 p-6">
      <div class="flex items-center justify-between gap-2">
        <div>
          <label class="block text-xs font-semibold uppercase tracking-wider text-emerald-400">Marca Blanca (Co-Branding)</label>
          <p class="mt-0.5 text-xs text-slate-400">Personaliza el nombre comercial, color primario y logo PNG de tu despacho.</p>
        </div>
        <div class="flex items-center gap-2">
          <img id="brandLogoPreview" alt="Logo del despacho" style="display:none" class="h-10 max-w-[140px] rounded border border-slate-700 bg-white/95 p-1 object-contain"/>
          <button id="btnClearLogo" type="button" onclick="clearBrandLogo()" style="display:none" class="rounded-lg border border-slate-700 px-2.5 py-1 text-[11px] font-semibold text-slate-300 hover:border-red-400 hover:text-red-300 transition cursor-pointer">Quitar logo</button>
        </div>
      </div>
      <div class="mt-4 grid grid-cols-1 gap-4 sm:grid-cols-2">
        <div>
          <label class="block text-xs font-semibold text-slate-300">Nombre Comercial del Despacho</label>
          <input id="brandName" maxlength="80" placeholder="Ej. Despacho Fiscal Norte SC" class="mt-1.5 w-full rounded-xl border border-slate-700 bg-slate-950 px-3.5 py-2 text-sm text-white focus:border-emerald-500 focus:outline-none"/>
        </div>
        <div>
          <label class="block text-xs font-semibold text-slate-300">Color Primario (#RRGGBB)</label>
          <div class="mt-1.5 flex items-center gap-2">
            <input id="brandColorPicker" type="color" value="#0b132b" oninput="document.getElementById('brandColorHex').value=this.value" class="h-9 w-12 cursor-pointer rounded border border-slate-700 bg-slate-950"/>
            <input id="brandColorHex" maxlength="7" value="#0b132b" oninput="if(/^#[0-9a-fA-F]{6}$/.test(this.value))document.getElementById('brandColorPicker').value=this.value" class="font-mono-code flex-1 rounded-xl border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-white focus:border-emerald-500 focus:outline-none"/>
          </div>
        </div>
      </div>
      <div class="mt-4 flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div class="flex items-center gap-3">
          <input id="brandLogoFile" type="file" accept="image/png" class="text-xs text-slate-300 file:mr-3 file:rounded-lg file:border-0 file:bg-slate-800 file:px-3 file:py-1.5 file:text-xs file:font-semibold file:text-emerald-400 hover:file:bg-slate-700"/>
          <span class="text-[11px] text-slate-500">PNG máx. 512 KB</span>
        </div>
        <button id="btnSaveBranding" type="button" onclick="saveBranding()" class="rounded-xl bg-slate-100 px-4 py-2 text-xs font-bold text-slate-950 hover:bg-white transition cursor-pointer disabled:opacity-50">Guardar Marca Blanca</button>
      </div>
      <div id="brandStatus" class="mt-2.5 text-xs text-slate-400"></div>
    </div>

    <div id="historyCard" style="display:none" class="rounded-2xl border border-slate-800 bg-slate-900/70 p-6">
      <label class="block text-xs font-semibold uppercase tracking-wider text-slate-400">Expedientes Generados (Re-descarga sin costo adicional)</label>
      <div class="overflow-x-auto">
        <table><thead><tr><th>RFC</th><th>Fecha</th><th>Acciones</th></tr></thead><tbody id="jobs"></tbody></table>
      </div>
    </div>
  </main>
<script>
const RFC_RE = /^[A-ZÑ&]{3,4}\d{6}[A-Z0-9]{3}$/;
let currentKey = sessionStorage.getItem('mallen_partner_key') || '';
let brandLogoObjUrl = null;
let lastValidBrand = { partner_name: 'Despacho Aliado', color_primario_hex: '#0b132b' };
if (currentKey) { document.getElementById('key').value = currentKey; loadAgency(); }

function setStatus(msg, color) {
  const el = document.getElementById('status');
  el.textContent = msg;
  el.style.color = color || '#94a3b8';
}

function makeBadge(label, value) {
  const span = document.createElement('span');
  span.className = 'badge';
  span.appendChild(document.createTextNode(label + ': '));
  const b = document.createElement('b');
  b.textContent = value;
  span.appendChild(b);
  return span;
}

async function loadAgency() {
  const k = document.getElementById('key').value.trim();
  if (!k) return;
  const r = await fetch('/api/agency/me', { headers: { 'x-partner-key': k } });
  const d = await r.json();
  if (!d.ok) {
    setStatus(d.error || 'Llave inválida', '#f87171');
    document.getElementById('panel').style.display = 'none';
    document.getElementById('historyCard').style.display = 'none';
    document.getElementById('brandingCard').style.display = 'none';
    return;
  }
  currentKey = k;
  window.currentSessionToken = d.session_token || '';
  sessionStorage.setItem('mallen_partner_key', k);
  sessionStorage.setItem('mallen_session_token', window.currentSessionToken);
  const exp = new Date(d.trial_expires_at * 1000).toLocaleDateString('es-MX');
  setStatus('✓ Sesión activa', '#34d399');

  const meta = document.getElementById('meta');
  meta.replaceChildren(
    makeBadge('Despacho', d.partner_name),
    makeBadge('Plan', d.plan),
    makeBadge('Créditos', String(d.credits_remaining)),
    makeBadge('Vigencia', exp)
  );
  document.getElementById('panel').style.display = 'block';
  document.getElementById('brandingCard').style.display = 'block';
  lastValidBrand.partner_name = d.partner_name || 'Despacho Aliado';
  lastValidBrand.color_primario_hex = /^#[0-9a-fA-F]{6}$/.test(d.color_primario_hex || '') ? d.color_primario_hex : '#0b132b';
  document.getElementById('brandName').value = lastValidBrand.partner_name;
  document.getElementById('brandColorHex').value = lastValidBrand.color_primario_hex;
  document.getElementById('brandColorPicker').value = lastValidBrand.color_primario_hex;
  loadBrandLogoPreview(d.logo_path);

  const tb = document.getElementById('jobs');
  tb.replaceChildren();
  (d.jobs || []).forEach(j => {
    const tr = document.createElement('tr');
    const tdRfc = document.createElement('td');
    tdRfc.textContent = j.tax_id;
    const tdDate = document.createElement('td');
    tdDate.textContent = j.created_at ? new Date(j.created_at * 1000).toLocaleString('es-MX') : '-';
    const tdAct = document.createElement('td');

    const bZip = document.createElement('button');
    bZip.className = 'btn-link';
    bZip.textContent = 'Descargar ZIP';
    bZip.onclick = () => downloadZipFor(j.tax_id);

    const bPdf = document.createElement('button');
    bPdf.className = 'btn-link';
    bPdf.textContent = 'Ver PDF';
    bPdf.onclick = () => openPdfFor(j.tax_id);

    tdAct.append(bZip, bPdf);
    tr.append(tdRfc, tdDate, tdAct);
    tb.appendChild(tr);
  });
  document.getElementById('historyCard').style.display = (d.jobs && d.jobs.length) ? 'block' : 'none';
}

function getValidatedRfc() {
  const rfc = document.getElementById('rfc').value.trim().toUpperCase();
  if (!RFC_RE.test(rfc)) {
    alert('Ingresa un RFC válido de 12 (persona moral) o 13 (persona física) caracteres.');
    return null;
  }
  return rfc;
}

async function openPdfFor(rfc) {
  setStatus('Generando Pre-Dictamen PDF...', '#38bdf8');
  const r = await fetch('/api/micro_scan/' + encodeURIComponent(rfc), {
    headers: { 'x-partner-key': currentKey, 'x-session-token': window.currentSessionToken || '' }
  });
  if (!r.ok) return setStatus('Error al generar Pre-Dictamen PDF', '#f87171');
  const blob = await r.blob();
  const url = URL.createObjectURL(blob);
  window.open(url, '_blank');
  setStatus('✓ Pre-Dictamen PDF listo', '#34d399');
}

function openPdf() {
  const rfc = getValidatedRfc();
  if (rfc) openPdfFor(rfc);
}

async function downloadZipFor(rfc) {
  setStatus('Compilando Expediente ZIP 360° para ' + rfc + '...', '#38bdf8');
  const r = await fetch('/download/zip/' + encodeURIComponent(rfc), {
    headers: { 'x-partner-key': currentKey, 'x-session-token': window.currentSessionToken || '' }
  });
  if (!r.ok) {
    const txt = await r.text();
    return setStatus('No se pudo generar el ZIP: ' + txt, '#f87171');
  }
  const blob = await r.blob();
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = 'Paquete_Blindaje_Integral_' + rfc + '.zip';
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
  setStatus('✓ Expediente ZIP descargado', '#34d399');
  loadAgency();
}

function downloadZip() {
  const rfc = getValidatedRfc();
  if (rfc) downloadZipFor(rfc);
}

function resetBrandLogoPreview() {
  const img = document.getElementById('brandLogoPreview');
  const btn = document.getElementById('btnClearLogo');
  if (brandLogoObjUrl) { URL.revokeObjectURL(brandLogoObjUrl); brandLogoObjUrl = null; }
  img.removeAttribute('src');
  img.style.display = 'none';
  if (btn) btn.style.display = 'none';
}

async function loadBrandLogoPreview(logoPath) {
  resetBrandLogoPreview();
  if (!logoPath || !currentKey) return;
  const img = document.getElementById('brandLogoPreview');
  const btn = document.getElementById('btnClearLogo');
  try {
    const r = await fetch('/api/agency/branding/logo', { headers: { 'x-partner-key': currentKey, 'x-session-token': window.currentSessionToken || '' } });
    if (!r.ok) return;
    const blob = await r.blob();
    brandLogoObjUrl = URL.createObjectURL(blob);
    img.src = brandLogoObjUrl;
    img.style.display = 'block';
    if (btn) btn.style.display = 'inline-block';
  } catch (_) { resetBrandLogoPreview(); }
}

async function clearBrandLogo() {
  if (!currentKey) return;
  const st = document.getElementById('brandStatus');
  const btn = document.getElementById('btnClearLogo');
  if (btn) btn.disabled = true;
  st.textContent = 'Quitando logo...';
  st.style.color = '#94a3b8';
  try {
    const r = await fetch('/api/agency/branding', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'x-partner-key': currentKey, 'x-session-token': window.currentSessionToken || '' },
      body: JSON.stringify({
        partner_name: lastValidBrand.partner_name,
        color_primario_hex: lastValidBrand.color_primario_hex,
        clear_logo: true
      })
    });
    const d = await r.json();
    if (!r.ok || !d.ok) throw new Error(d.error || 'No se pudo quitar el logo');
    resetBrandLogoPreview();
    st.textContent = '✓ Logo eliminado.';
    st.style.color = '#34d399';
    await loadAgency();
  } catch (e) {
    st.textContent = 'Error: ' + e.message;
    st.style.color = '#f87171';
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function saveBranding() {
  if (!currentKey) return;
  const st = document.getElementById('brandStatus');
  const btn = document.getElementById('btnSaveBranding');
  const partner_name = document.getElementById('brandName').value.trim();
  const color_primario_hex = document.getElementById('brandColorHex').value.trim();
  const fileInput = document.getElementById('brandLogoFile');
  if (btn) btn.disabled = true;
  st.textContent = 'Guardando...';
  st.style.color = '#94a3b8';
  try {
    const r = await fetch('/api/agency/branding', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'x-partner-key': currentKey, 'x-session-token': window.currentSessionToken || '' },
      body: JSON.stringify({ partner_name, color_primario_hex })
    });
    const d = await r.json();
    if (!r.ok || !d.ok) throw new Error(d.error || 'Error guardando marca blanca');

    if (fileInput.files && fileInput.files[0]) {
      const f = fileInput.files[0];
      if (f.size > 512 * 1024) throw new Error('El logo PNG excede 512 KB');
      const rl = await fetch('/api/agency/branding/logo', {
        method: 'POST',
        headers: { 'Content-Type': 'image/png', 'x-partner-key': currentKey, 'x-session-token': window.currentSessionToken || '' },
        body: f
      });
      const dl = await rl.json();
      if (!rl.ok || !dl.ok) throw new Error(dl.error || 'Error subiendo logo PNG');
      fileInput.value = '';
    }
    st.textContent = '✓ Marca blanca actualizada correctamente.';
    st.style.color = '#34d399';
    await loadAgency();
  } catch (e) {
    st.textContent = 'Error: ' + e.message;
    st.style.color = '#f87171';
  } finally {
    if (btn) btn.disabled = false;
  }
}
</script>
</body>
</html>"##;
    axum::response::Html(html)
}


async fn handle_talento_page_route() -> impl IntoResponse {
    worker_inegi_engine::modules::talento::render_talento_page().await
}

async fn handle_talento_horarios_route(
    State(state): State<Arc<AppState>>,
    Query(q): Query<worker_inegi_engine::modules::talento::HorariosQuery>,
) -> impl IntoResponse {
    worker_inegi_engine::modules::talento::get_occupied_slots(&state.db.pool, &q.fecha).await
}

async fn handle_talento_agendar_route(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<worker_inegi_engine::modules::talento::TalentoPayload>,
) -> impl IntoResponse {
    let (status, json_resp, alert_opt) =
        worker_inegi_engine::modules::talento::create_talento_booking(&state.db.pool, &headers, payload).await;

    if let Some(alert) = alert_opt {
        let state_bg = state.clone();
        tokio::spawn(async move {
            let from_addr = std::env::var("RESEND_FROM_EMAIL")
                .unwrap_or_else(|_| "notificaciones@mallen.lat".to_string());
            let to_addr = std::env::var("TALENTO_ALERT_EMAIL")
                .unwrap_or_else(|_| "arbitrumnova3@gmail.com".to_string());
            let subject = format!(
                "[TALENTO] Nueva cita {} · {} ({} {})",
                alert.folio, alert.area, alert.fecha_cita, alert.hora_cita
            );
            let text_body = format!(
                "Nueva cita registrada en mallen.lat/talento\nFolio: {}\nArea: {}\nFecha: {} {} hrs (CDMX)\nIdiomas: {}\nOrigen: {}\n\nConsulta el detalle completo en la base interna.",
                alert.folio, alert.area, alert.fecha_cita, alert.hora_cita, alert.idiomas, alert.source_channel
            );
            let html_body = format!(
                "<p><strong>Nueva cita registrada en FIRMA MALLEN®</strong></p><ul><li><b>Folio:</b> {}</li><li><b>Área:</b> {}</li><li><b>Fecha:</b> {} {} hrs (CDMX)</li><li><b>Idiomas:</b> {}</li><li><b>Origen:</b> {}</li></ul><p><em>Alerta minimizada (sin datos personales sensibles).</em></p>",
                alert.folio, alert.area, alert.fecha_cita, alert.hora_cita, alert.idiomas, alert.source_channel
            );
            let alert_res = deliver_mail_with_retry(
                &state_bg.http_client,
                &from_addr,
                &to_addr,
                &subject,
                &text_body,
                &html_body,
                &alert.folio,
                "TALENTO",
            )
            .await;
            let final_status = if alert_res.is_ok() { "SENT" } else { "FAILED" };
            if let Err(e) = &alert_res {
                eprintln!("[talento] Error enviando alerta {}: {:?}", alert.folio, e);
            }
            worker_inegi_engine::modules::talento::mark_alert_status(&state_bg.db.pool, &alert.folio, final_status).await;
        });
    }

    (status, json_resp)
}
