use axum::{
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    Json,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::OnceCell;

static TALENTO_SCHEMA_READY: OnceCell<()> = OnceCell::const_new();
static FOLIO_SEQ: AtomicU64 = AtomicU64::new(1);

const VALID_AREAS: &[&str] = &[
    "Ingeniero de Software",
    "Ejecutivo Comercial",
    "Reclutador",
    "Supervisor",
];

#[derive(Deserialize)]
pub struct TalentoPayload {
    pub nombre: String,
    pub email: Option<String>,
    pub telefono: String,
    pub area: String,
    pub idiomas: String,
    pub idiomas_tags: Option<Vec<String>>,
    pub enlace: Option<String>,
    pub nda_nota: Option<String>,
    pub extra_json: Option<serde_json::Value>,
    pub ubicacion: Option<String>,
    pub resumen: String,
    pub fecha_cita: Option<String>,
    pub hora_cita: Option<String>,
    pub source_channel: Option<String>,
    pub acepta_modelo: bool,
    pub acepta_privacidad: Option<bool>,
    pub form_loaded_at: Option<i64>,
    pub website: Option<String>,
}

#[derive(Deserialize)]
pub struct HorariosQuery {
    pub fecha: String,
}

#[derive(Serialize)]
pub struct TalentoResponse {
    pub ok: bool,
    pub folio: Option<String>,
    pub warning: Option<String>,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct HorariosResponse {
    pub fecha: String,
    pub ocupados: Vec<String>,
}

pub struct TalentoAlertInfo {
    pub folio: String,
    pub area: String,
    pub fecha_cita: String,
    pub hora_cita: String,
    pub idiomas: String,
    pub source_channel: String,
}

async fn ensure_table(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    TALENTO_SCHEMA_READY
        .get_or_try_init(|| async {
            sqlx::query(
                "CREATE TABLE IF NOT EXISTS talento_citas (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    folio TEXT UNIQUE NOT NULL,
                    status TEXT NOT NULL DEFAULT 'ACTIVA',
                    motivo_estatus TEXT NOT NULL DEFAULT '',
                    nombre TEXT NOT NULL,
                    email TEXT NOT NULL DEFAULT '',
                    telefono TEXT NOT NULL,
                    area TEXT NOT NULL,
                    idiomas TEXT NOT NULL,
                    idiomas_tags TEXT NOT NULL DEFAULT '[\"ES\"]',
                    enlace TEXT NOT NULL DEFAULT '',
                    nda_nota TEXT NOT NULL DEFAULT '',
                    extra_json TEXT NOT NULL DEFAULT '{}',
                    ubicacion TEXT NOT NULL DEFAULT '',
                    resumen TEXT NOT NULL,
                    fecha_cita TEXT NOT NULL DEFAULT 'DIRECTO',
                    hora_cita TEXT NOT NULL DEFAULT 'WA',
                    source_channel TEXT NOT NULL DEFAULT 'directo',
                    acepta_modelo INTEGER NOT NULL DEFAULT 1,
                    acepta_privacidad INTEGER NOT NULL DEFAULT 1,
                    client_ip TEXT NOT NULL DEFAULT '',
                    alert_status TEXT NOT NULL DEFAULT 'SKIPPED',
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                )",
            )
            .execute(pool)
            .await?;
            Ok(())
        })
        .await
        .map(|_| ())
}

fn generate_unique_folio(telefono: &str, area: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = FOLIO_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = DefaultHasher::new();
    nanos.hash(&mut hasher);
    seq.hash(&mut hasher);
    telefono.hash(&mut hasher);
    area.hash(&mut hasher);
    format!("MLN-TAL-{:08X}", hasher.finish() & 0xFFFF_FFFF)
}

fn sanitize_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().count() > 250 || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("El enlace tiene un formato inválido o excede el límite.");
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("javascript:") || lower.starts_with("data:") || lower.starts_with("vbscript:") {
        return Err("Esquema de enlace no permitido.");
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Ok(trimmed.to_string())
    } else if trimmed.contains('.') {
        Ok(format!("https://{}", trimmed))
    } else {
        Err("Ingresa un enlace web válido (ej. github.com/usuario).")
    }
}

fn err_resp(status: StatusCode, msg: &str) -> (StatusCode, Json<TalentoResponse>, Option<TalentoAlertInfo>) {
    (
        status,
        Json(TalentoResponse {
            ok: false,
            folio: None,
            warning: None,
            error: Some(msg.to_string()),
        }),
        None,
    )
}

pub async fn render_talento_page() -> impl IntoResponse {
    match tokio::fs::read_to_string("public/talento.html").await {
        Ok(html) => (StatusCode::OK, Html(html)).into_response(),
        Err(e) => {
            eprintln!("[talento] Error leyendo public/talento.html: {}", e);
            (StatusCode::NOT_FOUND, "Página de convocatoria no disponible").into_response()
        }
    }
}

pub async fn get_occupied_slots(_pool: &SqlitePool, fecha_raw: &str) -> (StatusCode, Json<HorariosResponse>) {
    (StatusCode::OK, Json(HorariosResponse { fecha: fecha_raw.trim().to_string(), ocupados: vec![] }))
}

pub async fn mark_alert_status(pool: &SqlitePool, folio: &str, status: &str) {
    let _ = sqlx::query(
        "UPDATE talento_citas SET alert_status = ?1, updated_at = CURRENT_TIMESTAMP WHERE folio = ?2",
    )
    .bind(status)
    .bind(folio)
    .execute(pool)
    .await;
}

pub async fn create_talento_booking(
    pool: &SqlitePool,
    headers: &HeaderMap,
    payload: TalentoPayload,
) -> (StatusCode, Json<TalentoResponse>, Option<TalentoAlertInfo>) {
    if payload.website.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
        return (
            StatusCode::OK,
            Json(TalentoResponse { ok: true, folio: Some("MLN-TAL-00000000".to_string()), warning: None, error: None }),
            None,
        );
    }

    if let Some(loaded_at) = payload.form_loaded_at {
        if Utc::now().timestamp() - loaded_at < 2 {
            return err_resp(StatusCode::BAD_REQUEST, "Envío demasiado rápido. Intenta nuevamente.");
        }
    }

    if !payload.acepta_modelo {
        return err_resp(StatusCode::BAD_REQUEST, "Debes confirmar la aceptación del esquema mercantil por resultados.");
    }

    let nombre = payload.nombre.trim();
    let telefono = payload.telefono.trim();
    let area = payload.area.trim();
    let idiomas = payload.idiomas.trim();
    let resumen = payload.resumen.trim();
    let email = payload.email.unwrap_or_default().trim().to_lowercase();
    let ubicacion = payload.ubicacion.unwrap_or_default().trim().to_string();

    if nombre.is_empty() || nombre.chars().count() > 120 {
        return err_resp(StatusCode::BAD_REQUEST, "Ingresa tu nombre (máximo 120 caracteres).");
    }
    if telefono.len() < 7 || telefono.chars().count() > 40 {
        return err_resp(StatusCode::BAD_REQUEST, "Ingresa un número de WhatsApp válido (incluye lada).");
    }
    if !VALID_AREAS.contains(&area) {
        return err_resp(StatusCode::BAD_REQUEST, "Selecciona un área válida.");
    }
    if idiomas.is_empty() || idiomas.chars().count() > 160 {
        return err_resp(StatusCode::BAD_REQUEST, "Indica los idiomas que dominas.");
    }
    if resumen.is_empty() || resumen.chars().count() > 1000 {
        return err_resp(StatusCode::BAD_REQUEST, "Escribe un resumen breve de tu experiencia (máximo 1000 caracteres).");
    }

    let enlace = match sanitize_url(payload.enlace.as_deref().unwrap_or("")) {
        Ok(u) => u,
        Err(msg) => return err_resp(StatusCode::BAD_REQUEST, msg),
    };

    let source_channel = payload
        .source_channel
        .unwrap_or_else(|| "directo".to_string())
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect::<String>();
    let source_channel = if source_channel.is_empty() { "directo".to_string() } else { source_channel };

    let client_ip = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .or_else(|| headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).and_then(|s| s.split(',').next()))
        .unwrap_or("")
        .trim()
        .to_string();

    if let Err(e) = ensure_table(pool).await {
        eprintln!("[talento] ensure_table error: {}", e);
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "Error interno al registrar.");
    }

    // Anti-abuso: máximo 2 registros por misma IP o mismo teléfono en 10 minutos
    let recent_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM talento_citas
         WHERE created_at >= datetime('now', '-10 minutes')
           AND (telefono = ?1 OR (client_ip != '' AND client_ip = ?2))",
    )
    .bind(telefono)
    .bind(&client_ip)
    .fetch_one(pool)
    .await
    .unwrap_or(0);

    if recent_count >= 2 {
        return err_resp(StatusCode::TOO_MANY_REQUESTS, "Ya recibimos tu registro recientemente. Espera unos minutos antes de enviar otro.");
    }

    let folio = generate_unique_folio(telefono, area);

    let res = sqlx::query(
        "INSERT INTO talento_citas
         (folio, status, nombre, email, telefono, area, idiomas, enlace, ubicacion, resumen, fecha_cita, hora_cita, source_channel, acepta_modelo, acepta_privacidad, client_ip, alert_status)
         VALUES (?1, 'ACTIVA', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'DIRECTO', 'WA', ?10, 1, 1, ?11, 'SKIPPED')",
    )
    .bind(&folio)
    .bind(nombre)
    .bind(&email)
    .bind(telefono)
    .bind(area)
    .bind(idiomas)
    .bind(&enlace)
    .bind(&ubicacion)
    .bind(resumen)
    .bind(&source_channel)
    .bind(&client_ip)
    .execute(pool)
    .await;

    match res {
        Ok(_) => (
            StatusCode::OK,
            Json(TalentoResponse { ok: true, folio: Some(folio), warning: None, error: None }),
            None,
        ),
        Err(e) => {
            eprintln!("[talento] SQLite insert error: {}", e);
            err_resp(StatusCode::INTERNAL_SERVER_ERROR, "No fue posible guardar tu registro.")
        }
    }
}
