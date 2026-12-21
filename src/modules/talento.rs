use axum::{
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    Json,
};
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
    pub enlace: Option<String>,
    pub ubicacion: String,
    pub resumen: String,
    pub fecha_cita: String,
    pub hora_cita: String,
    pub acepta_modelo: bool,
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
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct HorariosResponse {
    pub fecha: String,
    pub ocupados: Vec<String>,
}

async fn ensure_table(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    TALENTO_SCHEMA_READY
        .get_or_try_init(|| async {
            sqlx::query(
                "CREATE TABLE IF NOT EXISTS talento_citas (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    folio TEXT UNIQUE NOT NULL,
                    nombre TEXT NOT NULL,
                    email TEXT NOT NULL,
                    telefono TEXT NOT NULL,
                    area TEXT NOT NULL,
                    idiomas TEXT NOT NULL,
                    enlace TEXT NOT NULL DEFAULT '',
                    ubicacion TEXT NOT NULL,
                    resumen TEXT NOT NULL,
                    fecha_cita TEXT NOT NULL,
                    hora_cita TEXT NOT NULL,
                    acepta_modelo INTEGER NOT NULL DEFAULT 1,
                    client_ip TEXT NOT NULL DEFAULT '',
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                    UNIQUE(fecha_cita, hora_cita)
                )",
            )
            .execute(pool)
            .await?;
            Ok(())
        })
        .await
        .map(|_| ())
}

fn is_valid_email(email: &str) -> bool {
    if email.len() < 5 || email.len() > 160 || email.contains(char::is_whitespace) {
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

fn is_valid_date_yyyy_mm_dd(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let Ok(y) = s[0..4].parse::<u32>() else { return false; };
    let Ok(m) = s[5..7].parse::<u32>() else { return false; };
    let Ok(d) = s[8..10].parse::<u32>() else { return false; };
    (2026..=2035).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)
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

fn bad_req(msg: &str) -> (StatusCode, Json<TalentoResponse>) {
    (
        StatusCode::BAD_REQUEST,
        Json(TalentoResponse {
            ok: false,
            folio: None,
            error: Some(msg.to_string()),
        }),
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
    if !is_valid_date_yyyy_mm_dd(&fecha) {
        return (StatusCode::OK, Json(HorariosResponse { fecha, ocupados: vec![] }));
    }
    if let Err(e) = ensure_table(pool).await {
        eprintln!("[talento] ensure_table error: {}", e);
        return (StatusCode::OK, Json(HorariosResponse { fecha, ocupados: vec![] }));
    }
    let ocupados: Vec<String> = sqlx::query_scalar(
        "SELECT hora_cita FROM talento_citas WHERE fecha_cita = ?1",
    )
    .bind(&fecha)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    (StatusCode::OK, Json(HorariosResponse { fecha, ocupados }))
}

pub async fn create_talento_booking(
    pool: &SqlitePool,
    headers: &HeaderMap,
    payload: TalentoPayload,
) -> (StatusCode, Json<TalentoResponse>) {
    if payload.website.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
        return (
            StatusCode::OK,
            Json(TalentoResponse {
                ok: true,
                folio: Some("MLN-TAL-00000000".to_string()),
                error: None,
            }),
        );
    }

    if !payload.acepta_modelo {
        return bad_req("Debes confirmar la aceptación del esquema mercantil por resultados.");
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
    if !is_valid_date_yyyy_mm_dd(fecha_cita) {
        return bad_req("Selecciona una fecha válida (YYYY-MM-DD).");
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
                error: Some("No fue posible procesar tu registro en este momento.".to_string()),
            }),
        );
    }

    let folio = generate_unique_folio(&email, fecha_cita, hora_cita);

    let res = sqlx::query(
        "INSERT INTO talento_citas
         (folio, nombre, email, telefono, area, idiomas, enlace, ubicacion, resumen, fecha_cita, hora_cita, acepta_modelo, client_ip)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, ?12)",
    )
    .bind(&folio)
    .bind(nombre)
    .bind(&email)
    .bind(telefono)
    .bind(area)
    .bind(idiomas)
    .bind(&enlace)
    .bind(ubicacion)
    .bind(resumen)
    .bind(fecha_cita)
    .bind(hora_cita)
    .bind(&client_ip)
    .execute(pool)
    .await;

    match res {
        Ok(_) => (
            StatusCode::OK,
            Json(TalentoResponse {
                ok: true,
                folio: Some(folio),
                error: None,
            }),
        ),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("UNIQUE constraint failed: talento_citas.fecha_cita, talento_citas.hora_cita") {
                return (
                    StatusCode::CONFLICT,
                    Json(TalentoResponse {
                        ok: false,
                        folio: None,
                        error: Some("Ese horario acaba de ser tomado. Selecciona otro horario disponible.".to_string()),
                    }),
                );
            }
            eprintln!("[talento] SQLite insert error: {}", msg);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(TalentoResponse {
                    ok: false,
                    folio: None,
                    error: Some("No fue posible registrar la cita. Intenta de nuevo.".to_string()),
                }),
            )
        }
    }
}
