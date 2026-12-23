use axum::{
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    Json,
};
use chrono::{Datelike, Duration, NaiveDate, Utc};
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

const VALID_SLOTS: &[&str] = &[
    "10:00", "11:30", "13:00", "16:00", "17:30", "19:00",
];

#[derive(Deserialize)]
pub struct TalentoPayload {
    pub nombre: String,
    pub email: String,
    pub telefono: String,
    pub area: String,
    pub idiomas: String,
    pub idiomas_tags: Option<Vec<String>>,
    pub enlace: Option<String>,
    pub nda_nota: Option<String>,
    pub extra_json: Option<serde_json::Value>,
    pub ubicacion: String,
    pub resumen: String,
    pub fecha_cita: String,
    pub hora_cita: String,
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
                    email TEXT NOT NULL,
                    telefono TEXT NOT NULL,
                    area TEXT NOT NULL,
                    idiomas TEXT NOT NULL,
                    idiomas_tags TEXT NOT NULL DEFAULT '[\"ES\"]',
                    enlace TEXT NOT NULL DEFAULT '',
                    nda_nota TEXT NOT NULL DEFAULT '',
                    extra_json TEXT NOT NULL DEFAULT '{}',
                    ubicacion TEXT NOT NULL,
                    resumen TEXT NOT NULL,
                    fecha_cita TEXT NOT NULL,
                    hora_cita TEXT NOT NULL,
                    source_channel TEXT NOT NULL DEFAULT 'directo',
                    acepta_modelo INTEGER NOT NULL DEFAULT 1,
                    acepta_privacidad INTEGER NOT NULL DEFAULT 1,
                    client_ip TEXT NOT NULL DEFAULT '',
                    alert_status TEXT NOT NULL DEFAULT 'PENDING',
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
                )",
            )
            .execute(pool)
            .await?;

            sqlx::query(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_talento_active_slot
                 ON talento_citas(fecha_cita, hora_cita)
                 WHERE status = 'ACTIVA'",
            )
            .execute(pool)
            .await?;
            Ok(())
        })
        .await
        .map(|_| ())
}

fn is_valid_email(email: &str) -> bool {
    if email.len() < 5
        || email.len() > 160
        || email.contains(char::is_whitespace)
        || email.chars().any(|c| c.is_control())
    {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.len() < 3 || domain.contains('@') {
        return false;
    }
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return false;
    }
    domain.contains('.')
}

fn validate_booking_date(s: &str) -> Result<NaiveDate, &'static str> {
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| "Selecciona una fecha válida (YYYY-MM-DD).")?;
    let cdmx_today = (Utc::now() - Duration::hours(6)).date_naive();
    if date < cdmx_today {
        return Err("No puedes agendar en una fecha pasada.");
    }
    if date.year() > 2035 {
        return Err("La fecha seleccionada está fuera de rango.");
    }
    match date.weekday() {
        chrono::Weekday::Sat | chrono::Weekday::Sun => {
            Err("Las entrevistas se agendan únicamente de lunes a viernes.")
        }
        _ => Ok(date),
    }
}

fn generate_unique_folio(email: &str, fecha: &str, hora: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = FOLIO_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = DefaultHasher::new();
    nanos.hash(&mut hasher);
    seq.hash(&mut hasher);
    email.hash(&mut hasher);
    fecha.hash(&mut hasher);
    hora.hash(&mut hasher);
    format!("MLN-TAL-{:08X}", hasher.finish() & 0xFFFF_FFFF)
}

fn bad_req(msg: &str) -> (StatusCode, Json<TalentoResponse>, Option<TalentoAlertInfo>) {
    (
        StatusCode::BAD_REQUEST,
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

pub async fn get_occupied_slots(pool: &SqlitePool, fecha_raw: &str) -> (StatusCode, Json<HorariosResponse>) {
    let fecha = fecha_raw.trim().to_string();
    if NaiveDate::parse_from_str(&fecha, "%Y-%m-%d").is_err() {
        return (StatusCode::OK, Json(HorariosResponse { fecha, ocupados: vec![] }));
    }
    if let Err(e) = ensure_table(pool).await {
        eprintln!("[talento] ensure_table error: {}", e);
        return (StatusCode::OK, Json(HorariosResponse { fecha, ocupados: vec![] }));
    }
    let ocupados: Vec<String> = sqlx::query_scalar(
        "SELECT hora_cita FROM talento_citas WHERE fecha_cita = ?1 AND status = 'ACTIVA'",
    )
    .bind(&fecha)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    (StatusCode::OK, Json(HorariosResponse { fecha, ocupados }))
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
    // Honeypot anti-spam
    if payload.website.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
        return (
            StatusCode::OK,
            Json(TalentoResponse {
                ok: true,
                folio: Some("MLN-TAL-00000000".to_string()),
                warning: None,
                error: None,
            }),
            None,
        );
    }

    // Validación de tiempo mínimo de llenado (anti-bot)
    if let Some(loaded_at) = payload.form_loaded_at {
        let now_secs = Utc::now().timestamp();
        if now_secs - loaded_at < 3 {
            return bad_req("Envío demasiado rápido. Revisa tus datos e intenta nuevamente.");
        }
    }

    if !payload.acepta_modelo {
        return bad_req("Debes confirmar la aceptación del esquema mercantil por resultados.");
    }
    if payload.acepta_privacidad == Some(false) {
        return bad_req("Debes aceptar el Aviso de Privacidad para continuar.");
    }

    let nombre = payload.nombre.trim();
    let email = payload.email.trim().to_lowercase();
    let telefono = payload.telefono.trim();
    let area = payload.area.trim();
    let idiomas = payload.idiomas.trim();
    let ubicacion = payload.ubicacion.trim();
    let resumen = payload.resumen.trim();
    let fecha_cita = payload.fecha_cita.trim();
    let hora_cita = payload.hora_cita.trim();

    if nombre.is_empty() || nombre.chars().count() > 120 {
        return bad_req("Ingresa un nombre válido (máximo 120 caracteres).");
    }
    if !is_valid_email(&email) {
        return bad_req("Ingresa un correo electrónico válido.");
    }
    if telefono.len() < 7 || telefono.chars().count() > 40 {
        return bad_req("Ingresa un teléfono válido.");
    }
    if !VALID_AREAS.contains(&area) {
        return bad_req("Selecciona un área válida.");
    }
    if idiomas.is_empty() || idiomas.chars().count() > 160 {
        return bad_req("Indica los idiomas que dominas (máximo 160 caracteres).");
    }
    if ubicacion.is_empty() || ubicacion.chars().count() > 120 {
        return bad_req("Indica tu ciudad y país de residencia (máximo 120 caracteres).");
    }
    if resumen.is_empty() || resumen.chars().count() > 1000 {
        return bad_req("El resumen de experiencia es obligatorio (máximo 1000 caracteres).");
    }
    if let Err(msg) = validate_booking_date(fecha_cita) {
        return bad_req(msg);
    }
    if !VALID_SLOTS.contains(&hora_cita) {
        return bad_req("Selecciona un horario válido de la agenda.");
    }

    let mut enlace = payload.enlace.unwrap_or_default().trim().to_string();
    if enlace.chars().count() > 250 {
        return bad_req("El enlace excede el límite permitido.");
    }
    if !enlace.is_empty() && !enlace.starts_with("http://") && !enlace.starts_with("https://") {
        enlace = format!("https://{}", enlace);
    }

    let nda_nota = payload.nda_nota.unwrap_or_default().trim().chars().take(400).collect::<String>();
    let source_channel = payload
        .source_channel
        .unwrap_or_else(|| "directo".to_string())
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect::<String>();
    let source_channel = if source_channel.is_empty() { "directo".to_string() } else { source_channel };

    let idiomas_tags_json = serde_json::to_string(
        &payload.idiomas_tags.unwrap_or_else(|| vec!["ES".to_string()]),
    )
    .unwrap_or_else(|_| "[\"ES\"]".to_string());

    let extra_json_str = payload
        .extra_json
        .map(|v| serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string()))
        .unwrap_or_else(|| "{}".to_string());
    if extra_json_str.len() > 2000 {
        return bad_req("Los datos adicionales exceden el tamaño permitido.");
    }

    let client_ip = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .or_else(|| headers.get("x-real-ip").and_then(|v| v.to_str().ok()))
        .unwrap_or("")
        .trim()
        .to_string();

    if let Err(e) = ensure_table(pool).await {
        eprintln!("[talento] ensure_table error: {}", e);
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(TalentoResponse {
                ok: false,
                folio: None,
                warning: None,
                error: Some("No fue posible procesar tu registro en este momento.".to_string()),
            }),
            None,
        );
    }

    // Aviso suave si el mismo correo ya tiene una cita activa futura
    let cdmx_today_str = (Utc::now() - Duration::hours(6)).format("%Y-%m-%d").to_string();
    let existing_folio: Option<String> = sqlx::query_scalar(
        "SELECT folio FROM talento_citas WHERE email = ?1 AND status = 'ACTIVA' AND fecha_cita >= ?2 LIMIT 1",
    )
    .bind(&email)
    .bind(&cdmx_today_str)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let warning = existing_folio.map(|f| {
        format!("Nota: ya existía una cita activa previa con este correo (folio {}).", f)
    });

    let folio = generate_unique_folio(&email, fecha_cita, hora_cita);

    let res = sqlx::query(
        "INSERT INTO talento_citas
         (folio, status, nombre, email, telefono, area, idiomas, idiomas_tags, enlace, nda_nota, extra_json, ubicacion, resumen, fecha_cita, hora_cita, source_channel, acepta_modelo, acepta_privacidad, client_ip, alert_status)
         VALUES (?1, 'ACTIVA', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 1, 1, ?16, 'PENDING')",
    )
    .bind(&folio)
    .bind(nombre)
    .bind(&email)
    .bind(telefono)
    .bind(area)
    .bind(idiomas)
    .bind(&idiomas_tags_json)
    .bind(&enlace)
    .bind(&nda_nota)
    .bind(&extra_json_str)
    .bind(ubicacion)
    .bind(resumen)
    .bind(fecha_cita)
    .bind(hora_cita)
    .bind(&source_channel)
    .bind(&client_ip)
    .execute(pool)
    .await;

    match res {
        Ok(_) => {
            let alert = TalentoAlertInfo {
                folio: folio.clone(),
                area: area.to_string(),
                fecha_cita: fecha_cita.to_string(),
                hora_cita: hora_cita.to_string(),
                idiomas: idiomas.to_string(),
                source_channel,
            };
            (
                StatusCode::OK,
                Json(TalentoResponse {
                    ok: true,
                    folio: Some(folio),
                    warning,
                    error: None,
                }),
                Some(alert),
            )
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("fecha_cita") && msg.contains("hora_cita") {
                return (
                    StatusCode::CONFLICT,
                    Json(TalentoResponse {
                        ok: false,
                        folio: None,
                        warning: None,
                        error: Some("Ese horario acaba de ser tomado. Selecciona otro horario disponible.".to_string()),
                    }),
                    None,
                );
            }
            eprintln!("[talento] SQLite insert error: {}", msg);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(TalentoResponse {
                    ok: false,
                    folio: None,
                    warning: None,
                    error: Some("No fue posible registrar la cita. Intenta de nuevo.".to_string()),
                }),
                None,
            )
        }
    }
}
