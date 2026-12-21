//! Capa de persistencia y consultas de baja latencia (<2ms) sobre SQLite en modo WAL.
//! Gestiona prospectos, sesiones completas de auditoría (`audit_sessions` para sincronía 1:1 Web-PDF),
//! idempotencia de Stripe y cruces con DENUE (FTS5), SAT 69/69-B, REPSE y SFP.

use crate::engine::cleaner::{normalize_canonical_rfc, normalize_company_name};
use crate::engine::models::AuditMasterJson;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    Row, SqlitePool,
};
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DenueRecord {
    pub id_denue: String,
    pub nom_estab: String,
    pub raz_social: String,
    pub codigo_scian: String,
    pub nombre_act: String,
    pub per_ocu: String,
    pub direccion: String,
    pub entidad: String,
    pub www: String,
    pub email: String,
    pub telefono: String,
}

#[derive(Clone)]
pub struct DbState {
    pub pool: SqlitePool,
}

impl DbState {
    pub async fn new(database_url: &str) -> Result<Self, sqlx::Error> {
        let connect_opts = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(10))
            .pragma("temp_store", "MEMORY")
            .pragma("cache_size", "-64000");

        let pool = SqlitePoolOptions::new()
            .max_connections(16)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(connect_opts)
            .await?;

        Ok(Self { pool })
    }

    pub async fn init_schema(&self) -> Result<(), sqlx::Error> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS checkout_dispute_evidence (
                session_id TEXT PRIMARY KEY,
                ref_code TEXT NOT NULL,
                plan_slug TEXT NOT NULL,
                amount_mxn INTEGER NOT NULL,
                client_ip TEXT NOT NULL,
                user_agent TEXT NOT NULL,
                disclaimer_version TEXT NOT NULL,
                disclaimer_sha256 TEXT NOT NULL,
                accepted_at_utc TEXT NOT NULL,
                paid_at_utc TEXT
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_dispute_ref_code ON checkout_dispute_evidence(ref_code)",
        )
        .execute(&self.pool)
        .await?;

        // 1. Tabla de prospectos
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS prospects (
                id TEXT PRIMARY KEY,
                tax_id TEXT NOT NULL,
                nombre TEXT NOT NULL,
                email TEXT,
                risk_score INTEGER NOT NULL,
                status TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_prospects_tax_id ON prospects(tax_id);
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 2. Tabla de Sesiones de Auditoría y Personalización Jurídica (Sincronía 100% Web <-> PDF <-> ZIP)
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS batch_jobs_progress (
                    job_id TEXT PRIMARY KEY,
                    total_items INTEGER NOT NULL,
                    last_completed_index INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    updated_at_utc TEXT DEFAULT (datetime('now'))
                );
                CREATE TABLE IF NOT EXISTS audit_snapshots (
                    snapshot_uuid TEXT PRIMARY KEY,
                    tax_id_key TEXT NOT NULL,
                    empresa_key TEXT NOT NULL,
                    emp_count INTEGER NOT NULL,
                    total_cents INTEGER NOT NULL,
                    risk_score INTEGER NOT NULL,
                    master_json_blob TEXT NOT NULL,
                    created_at_utc TEXT DEFAULT (datetime('now'))
                );
                CREATE INDEX IF NOT EXISTS idx_audit_snapshots_tax_uuid ON audit_snapshots(tax_id_key, snapshot_uuid);
                CREATE TABLE IF NOT EXISTS audit_sessions (
                tax_id TEXT PRIMARY KEY,
                master_json TEXT NOT NULL,
                is_accredited INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 2b. Tablas de Mallen Core (Agencias / Despachos y Jobs)
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS agency_accounts (
                api_key TEXT PRIMARY KEY,
                partner_name TEXT NOT NULL,
                email TEXT DEFAULT '',
                plan TEXT DEFAULT 'trial_30d',
                credits_remaining INTEGER DEFAULT 5,
                trial_expires_at INTEGER NOT NULL,
                active INTEGER DEFAULT 1,
                created_at INTEGER DEFAULT (strftime('%s','now')),
                color_primario_hex TEXT NOT NULL DEFAULT '#0b132b',
                logo_path TEXT NOT NULL DEFAULT '',
                stripe_customer_id TEXT NOT NULL DEFAULT '',
                checkout_session_id TEXT NOT NULL DEFAULT ''
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS agency_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                api_key TEXT NOT NULL,
                tax_id TEXT NOT NULL,
                created_at INTEGER DEFAULT (strftime('%s','now')),
                UNIQUE(api_key, tax_id)
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        // Migración idempotente de marca blanca y Stripe en agency_accounts
        for alter_sql in [
            "ALTER TABLE agency_accounts ADD COLUMN color_primario_hex TEXT NOT NULL DEFAULT '#0b132b'",
            "ALTER TABLE agency_accounts ADD COLUMN logo_path TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE agency_accounts ADD COLUMN stripe_customer_id TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE agency_accounts ADD COLUMN checkout_session_id TEXT NOT NULL DEFAULT ''",
        ] {
            if let Err(e) = sqlx::query(alter_sql).execute(&self.pool).await {
                let msg = e.to_string().to_lowercase();
                if !msg.contains("duplicate column name") {
                    tracing::warn!("Error en migración agency_accounts ({}): {}", alter_sql, e);
                }
            }
        }

        // Reemplazar índice no único previo por índice único parcial (anti-doble aprovisionamiento)
        sqlx::query("DROP INDEX IF EXISTS idx_agency_checkout_session")
            .execute(&self.pool)
            .await?;

        sqlx::query(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_agency_checkout_session_uniq              ON agency_accounts(checkout_session_id)              WHERE checkout_session_id != ''",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_agency_stripe_customer ON agency_accounts(stripe_customer_id) WHERE stripe_customer_id != ''",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_agency_email_norm ON agency_accounts(LOWER(TRIM(email))) WHERE email != ''",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS agency_credit_ledger (
                session_id TEXT PRIMARY KEY,
                api_key TEXT NOT NULL,
                plan TEXT NOT NULL,
                credits_added INTEGER NOT NULL,
                validity_days INTEGER NOT NULL,
                is_renewal INTEGER NOT NULL DEFAULT 0,
                backup_email_sent_at TEXT NOT NULL DEFAULT '',
                sales_rep TEXT NOT NULL DEFAULT '',
                created_at INTEGER DEFAULT (strftime('%s','now'))
            )
            "#,
        )
        .execute(&self.pool)
        .await?;

        for alter_sql in [
            "ALTER TABLE agency_accounts ADD COLUMN sales_rep TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE agency_accounts ADD COLUMN active_session_token TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE agency_credit_ledger ADD COLUMN sales_rep TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE agency_credit_ledger ADD COLUMN backup_email_sent_at TEXT NOT NULL DEFAULT ''",
        ] {
            if let Err(e) = sqlx::query(alter_sql).execute(&self.pool).await {
                if !e.to_string().to_lowercase().contains("duplicate column name") {
                    return Err(e);
                }
            }
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_ledger_sales_rep ON agency_credit_ledger(sales_rep) WHERE sales_rep != ''",
        )
        .execute(&self.pool)
        .await?;

        // 3. Tabla de Idempotencia para Webhooks de Stripe
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS processed_webhooks (
                event_id TEXT PRIMARY KEY,
                tax_id TEXT,
                processed_at TEXT NOT NULL
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 4. SAT Artículo 69-B (EFOS)
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS sat_69b_efos (
                rfc TEXT PRIMARY KEY,
                razon_social TEXT NOT NULL,
                situacion TEXT NOT NULL,
                oficio_global TEXT
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 5. SAT Artículo 69
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS sat_69_incumplidos (
                rfc TEXT PRIMARY KEY,
                razon_social TEXT NOT NULL,
                supuesto TEXT NOT NULL
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 6. STPS Padrón REPSE
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS stps_repse (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                rfc TEXT,
                razon_social_norm TEXT NOT NULL,
                folio_repse TEXT NOT NULL,
                estado_registro TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_repse_rfc ON stps_repse(rfc);
            CREATE INDEX IF NOT EXISTS idx_repse_razon ON stps_repse(razon_social_norm);
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 7. SFP Sancionados
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS sfp_sancionados (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                rfc TEXT,
                razon_social_norm TEXT NOT NULL,
                expediente TEXT,
                causa TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_sfp_rfc ON sfp_sancionados(rfc);
            CREATE INDEX IF NOT EXISTS idx_sfp_razon ON sfp_sancionados(razon_social_norm);
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 8. PROFECO Buró Comercial y RRPAC
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS profeco_buro (
                razon_social_norm TEXT PRIMARY KEY,
                quejas_totales INTEGER NOT NULL DEFAULT 0,
                registro_rrpac TEXT
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        // 9. INEGI DENUE + FTS5
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS denue_units (
                id_denue TEXT PRIMARY KEY,
                nom_estab TEXT NOT NULL,
                raz_social TEXT NOT NULL,
                nombre_norm TEXT NOT NULL,
                codigo_scian TEXT NOT NULL,
                nombre_act TEXT NOT NULL,
                per_ocu TEXT NOT NULL,
                direccion TEXT NOT NULL,
                entidad TEXT NOT NULL,
                www TEXT NOT NULL,
                email TEXT NOT NULL,
                telefono TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_denue_scian ON denue_units(codigo_scian);
            CREATE INDEX IF NOT EXISTS idx_denue_www ON denue_units(www);
            CREATE INDEX IF NOT EXISTS idx_denue_nombre_norm ON denue_units(nombre_norm);

            CREATE VIRTUAL TABLE IF NOT EXISTS denue_fts USING fts5(
                id_denue UNINDEXED,
                nombre_norm,
                www
            );
            "#,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Guarda o actualiza la sesión completa de auditoría (`AuditMasterJson` + `LegalDossierInput`)
    /// para que el PDF y los 7 Kits Legales reflejen exactamente los mismos datos y montos que la Web.
    pub async fn save_audit_session(
        &self,
        tax_id: &str,
        master: &AuditMasterJson,
        is_accredited: bool,
    ) -> Result<(), sqlx::Error> {
        let clean_tax = tax_id.trim().to_uppercase();
        let json_str = serde_json::to_string(master).unwrap_or_default();
        let now = Utc::now().to_rfc3339();
        let acc_int = if is_accredited { 1 } else { 0 };

        sqlx::query(
            r#"
            INSERT INTO audit_sessions (tax_id, master_json, is_accredited, updated_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(tax_id) DO UPDATE SET
                master_json = excluded.master_json,
                is_accredited = CASE WHEN audit_sessions.is_accredited = 1 THEN 1 ELSE excluded.is_accredited END,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&clean_tax)
        .bind(&json_str)
        .bind(acc_int)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Recupera la sesión exacta de auditoría y si la empresa ya está acreditada/blindada (`is_accredited`).
    pub async fn get_audit_session(
        &self,
        tax_id: &str,
    ) -> Result<Option<(AuditMasterJson, bool)>, sqlx::Error> {
        let clean_tax = tax_id.trim().to_uppercase();
        let row = sqlx::query(
            "SELECT master_json, is_accredited FROM audit_sessions WHERE tax_id = ?1 LIMIT 1",
        )
        .bind(&clean_tax)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(r) = row {
            let json_str: String = r.get("master_json");
            let is_acc: i64 = r.get("is_accredited");
            if let Ok(parsed) = serde_json::from_str::<AuditMasterJson>(&json_str) {
                return Ok(Some((parsed, is_acc == 1)));
            }
        }
        Ok(None)
    }

    pub async fn insert_prospect(
        &self,
        tax_id: &str,
        nombre: &str,
        email: Option<&str>,
        risk_score: u32,
        status: &str,
    ) -> Result<String, sqlx::Error> {
        let id = Uuid::new_v4().to_string();
        let created_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            INSERT INTO prospects (id, tax_id, nombre, email, risk_score, status, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            "#,
        )
        .bind(&id)
        .bind(tax_id)
        .bind(nombre)
        .bind(email)
        .bind(risk_score)
        .bind(status)
        .bind(&created_at)
        .execute(&self.pool)
        .await?;

        Ok(id)
    }

    pub async fn save_prospect(
        &self,
        tax_id: &str,
        nombre: &str,
        email: &str,
        risk_score: u32,
    ) -> Result<String, sqlx::Error> {
        let email_opt = if email.trim().is_empty() {
            None
        } else {
            Some(email.trim())
        };

        self.insert_prospect(
            tax_id,
            nombre,
            email_opt,
            risk_score,
            "LEAD_CAPTURED_FREE_PDF",
        )
        .await
    }

    pub async fn update_status_to_paid(&self, tax_id: &str) -> Result<(), sqlx::Error> {
        let clean_tax = tax_id.trim().to_uppercase();
        sqlx::query(
            r#"
            UPDATE prospects 
            SET status = 'PAID_CLIENT_KIT_DELIVERED' 
            WHERE tax_id = ?1
            "#,
        )
        .bind(&clean_tax)
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r#"
            UPDATE audit_sessions
            SET is_accredited = 1
            WHERE tax_id = ?1
            "#,
        )
        .bind(&clean_tax)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn register_webhook_once(
        &self,
        event_id: &str,
        tax_id: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let now = Utc::now().to_rfc3339();
        let res = sqlx::query(
            r#"
            INSERT OR IGNORE INTO processed_webhooks (event_id, tax_id, processed_at)
            VALUES (?1, ?2, ?3)
            "#,
        )
        .bind(event_id)
        .bind(tax_id)
        .bind(now)
        .execute(&self.pool)
        .await?;

        Ok(res.rows_affected() == 1)
    }

    pub async fn check_sat_69b_by_rfc(&self, raw_rfc: &str) -> Result<String, sqlx::Error> {
        let Some(canonical_rfc) = normalize_canonical_rfc(raw_rfc) else {
            return Ok("RFC_FORMATO_NO_CANONICO".to_string());
        };

        let row = sqlx::query("SELECT situacion FROM sat_69b_efos WHERE rfc = ?1 LIMIT 1")
            .bind(&canonical_rfc)
            .fetch_optional(&self.pool)
            .await?;

        match row {
            Some(r) => Ok(r.get::<String, _>("situacion")),
            None => Ok("LIMPIO".to_string()),
        }
    }

    pub async fn check_sat_69_by_rfc(&self, raw_rfc: &str) -> Result<String, sqlx::Error> {
        let Some(canonical_rfc) = normalize_canonical_rfc(raw_rfc) else {
            return Ok("LIMPIO".to_string());
        };

        let row = sqlx::query("SELECT supuesto FROM sat_69_incumplidos WHERE rfc = ?1 LIMIT 1")
            .bind(&canonical_rfc)
            .fetch_optional(&self.pool)
            .await?;

        match row {
            Some(r) => Ok(r.get::<String, _>("supuesto")),
            None => Ok("LIMPIO".to_string()),
        }
    }

    pub async fn check_repse_status(
        &self,
        raw_rfc: &str,
        razon_social: &str,
    ) -> Result<bool, sqlx::Error> {
        if let Some(rfc) = normalize_canonical_rfc(raw_rfc) {
            let row = sqlx::query("SELECT 1 FROM stps_repse WHERE rfc = ?1 LIMIT 1")
                .bind(rfc)
                .fetch_optional(&self.pool)
                .await?;
            if row.is_some() {
                return Ok(true);
            }
        }

        let norm_name = normalize_company_name(razon_social);
        if norm_name.len() >= 4 {
            let row = sqlx::query("SELECT 1 FROM stps_repse WHERE razon_social_norm = ?1 LIMIT 1")
                .bind(norm_name)
                .fetch_optional(&self.pool)
                .await?;
            return Ok(row.is_some());
        }

        Ok(false)
    }

    pub async fn check_sfp_sanctioned(
        &self,
        raw_rfc: &str,
        razon_social: &str,
    ) -> Result<bool, sqlx::Error> {
        if let Some(rfc) = normalize_canonical_rfc(raw_rfc) {
            let row = sqlx::query("SELECT 1 FROM sfp_sancionados WHERE rfc = ?1 LIMIT 1")
                .bind(rfc)
                .fetch_optional(&self.pool)
                .await?;
            if row.is_some() {
                return Ok(true);
            }
        }

        let norm_name = normalize_company_name(razon_social);
        if norm_name.len() >= 4 {
            let row = sqlx::query(
                "SELECT 1 FROM sfp_sancionados WHERE razon_social_norm = ?1 LIMIT 1",
            )
            .bind(norm_name)
            .fetch_optional(&self.pool)
            .await?;
            return Ok(row.is_some());
        }

        Ok(false)
    }

    pub async fn find_denue_by_name_or_domain(
        &self,
        domain: Option<&str>,
        company_name: Option<&str>,
    ) -> Result<Option<DenueRecord>, sqlx::Error> {
        if let Some(dom) = domain {
            let clean_dom = dom
                .trim()
                .to_lowercase()
                .replace("https://", "")
                .replace("http://", "")
                .replace("www.", "")
                .split('/')
                .next()
                .unwrap_or("")
                .to_string();

            if !clean_dom.is_empty() {
                let row = sqlx::query(
                    r#"
                    SELECT id_denue, nom_estab, raz_social, codigo_scian, nombre_act,
                           per_ocu, direccion, entidad, www, email, telefono
                    FROM denue_units
                    WHERE www LIKE ?1
                    LIMIT 1
                    "#,
                )
                .bind(format!("%{}%", clean_dom))
                .fetch_optional(&self.pool)
                .await?;

                if let Some(r) = row {
                    return Ok(Some(Self::map_denue_row(r)));
                }
            }
        }

        if let Some(name) = company_name {
            let norm = normalize_company_name(name);
            if norm.len() >= 3 {
                let row = sqlx::query(
                    r#"
                    SELECT id_denue, nom_estab, raz_social, codigo_scian, nombre_act,
                           per_ocu, direccion, entidad, www, email, telefono
                    FROM denue_units
                    WHERE nombre_norm = ?1
                    LIMIT 1
                    "#,
                )
                .bind(&norm)
                .fetch_optional(&self.pool)
                .await?;

                if let Some(r) = row {
                    return Ok(Some(Self::map_denue_row(r)));
                }
            }
        }

        Ok(None)
    }

    fn map_denue_row(r: sqlx::sqlite::SqliteRow) -> DenueRecord {
        DenueRecord {
            id_denue: r.get("id_denue"),
            nom_estab: r.get("nom_estab"),
            raz_social: r.get("raz_social"),
            codigo_scian: r.get("codigo_scian"),
            nombre_act: r.get("nombre_act"),
            per_ocu: r.get("per_ocu"),
            direccion: r.get("direccion"),
            entidad: r.get("entidad"),
            www: r.get("www"),
            email: r.get("email"),
            telefono: r.get("telefono"),
        }
    }

    pub async fn process_arco_optout(
        &self,
        target: &str,
        email: &str,
        motivo: &str,
    ) -> String {
        let clean = target.trim().to_uppercase();
        let _ = sqlx::query("DELETE FROM audit_cache WHERE upper(tax_id) = ?1 OR master_json LIKE ?2")
            .bind(&clean)
            .bind(format!("%{}%", clean))
            .execute(&self.pool)
            .await;

        let folio = format!(
            "ARCO-MALLEN-{}",
            &crate::engine::cleaner::sha256_hex(&format!("{}:{}:{}", clean, email, motivo))[..10].to_uppercase()
        );
        let _ = sqlx::query(
            "INSERT OR REPLACE INTO arco_optouts (folio, tax_id_or_domain, solicitante_email, motivo) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(&folio)
        .bind(&clean)
        .bind(email.trim())
        .bind(motivo)
        .execute(&self.pool)
        .await;

        folio
    }

    pub async fn log_delivery_receipt(
        &self,
        tax_id: &str,
        artifact_type: &str,
        artifact_sha256: &str,
    ) {
        let receipt_id = format!("ACK-{}-{}", tax_id, &artifact_sha256[..8].to_uppercase());
        let _ = sqlx::query(
            "INSERT OR REPLACE INTO delivery_receipts (receipt_id, tax_id, artifact_type, artifact_sha256) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(&receipt_id)
        .bind(tax_id)
        .bind(artifact_type)
        .bind(artifact_sha256)
        .execute(&self.pool)
        .await;
    }

}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgencyAccount {
    pub api_key: String,
    pub partner_name: String,
    pub email: String,
    pub plan: String,
    pub credits_remaining: i64,
    pub trial_expires_at: i64,
    pub active: bool,
    pub color_primario_hex: String,
    pub logo_path: String,
    pub stripe_customer_id: String,
}

pub fn sanitize_hex_color(raw: &str) -> String {
    let s = raw.trim();
    if s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        s.to_lowercase()
    } else {
        "#0b132b".to_string()
    }
}

pub fn sanitize_sales_rep(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(32)
        .collect();
    if clean.len() < 2 {
        String::new()
    } else {
        clean
    }
}

pub fn sanitize_logo_filename(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty()
        || s.contains("..")
        || s.contains('/')
        || s.contains('\\')
        || !s.to_lowercase().ends_with(".png")
        || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return String::new();
    }
    s.to_string()
}

impl DbState {
    pub async fn save_checkout_evidence(
        &self,
        session_id: &str,
        ref_code: &str,
        plan_slug: &str,
        amount_mxn: i64,
        client_ip: &str,
        user_agent: &str,
        disclaimer_version: &str,
        disclaimer_sha256: &str,
        accepted_at_utc: &str,
    ) -> Result<(), String> {
        sqlx::query(
            "INSERT INTO checkout_dispute_evidence              (session_id, ref_code, plan_slug, amount_mxn, client_ip, user_agent, disclaimer_version, disclaimer_sha256, accepted_at_utc)              VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)              ON CONFLICT(session_id) DO NOTHING",
        )
        .bind(session_id)
        .bind(ref_code)
        .bind(plan_slug)
        .bind(amount_mxn)
        .bind(client_ip)
        .bind(user_agent)
        .bind(disclaimer_version)
        .bind(disclaimer_sha256)
        .bind(accepted_at_utc)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    pub async fn mark_checkout_evidence_paid(
        &self,
        session_id: &str,
        paid_at_utc: &str,
    ) -> Result<u64, String> {
        sqlx::query(
            "UPDATE checkout_dispute_evidence SET paid_at_utc = COALESCE(paid_at_utc, ?1) WHERE session_id = ?2",
        )
        .bind(paid_at_utc)
        .bind(session_id)
        .execute(&self.pool)
        .await
        .map(|res| res.rows_affected())
        .map_err(|e| e.to_string())
    }

    pub async fn provision_agency_from_checkout(
        &self,
        session_id: &str,
        stripe_customer_id: &str,
        plan: &str,
        credits: i64,
        validity_days: i64,
        email: &str,
        partner_name: &str,
        sales_rep: &str,
    ) -> Result<String, String> {
        match self
            .provision_agency_from_checkout_tx(
                session_id,
                stripe_customer_id,
                plan,
                credits,
                validity_days,
                email,
                partner_name,
                sales_rep,
            )
            .await
        {
            Ok(key) => Ok(key),
            Err(err) => {
                // Si hubo carrera concurrente por el mismo session_id, re-consultar el ledger/cuenta
                let low = err.to_lowercase();
                if low.contains("unique") || low.contains("constraint") || low.contains("locked") || low.contains("busy") {
                    if let Ok(Some((key,))) = sqlx::query_as::<_, (String,)>(
                        "SELECT api_key FROM agency_credit_ledger WHERE session_id = ?1 LIMIT 1",
                    )
                    .bind(session_id)
                    .fetch_optional(&self.pool)
                    .await
                    {
                        return Ok(key);
                    }
                    if let Ok(Some((key,))) = sqlx::query_as::<_, (String,)>(
                        "SELECT api_key FROM agency_accounts WHERE checkout_session_id = ?1 AND checkout_session_id != '' LIMIT 1",
                    )
                    .bind(session_id)
                    .fetch_optional(&self.pool)
                    .await
                    {
                        return Ok(key);
                    }
                }
                Err(err)
            }
        }
    }

    async fn provision_agency_from_checkout_tx(
        &self,
        session_id: &str,
        stripe_customer_id: &str,
        plan: &str,
        credits: i64,
        validity_days: i64,
        email: &str,
        partner_name: &str,
        sales_rep: &str,
    ) -> Result<String, String> {
        let clean_rep = sanitize_sales_rep(sales_rep);
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;

        // 1. Idempotencia estricta por session_id (ledger + compatibilidad legacy)
        let in_ledger: Option<(String,)> = sqlx::query_as(
            "SELECT api_key FROM agency_credit_ledger WHERE session_id = ?1 LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        if let Some((key,)) = in_ledger {
            tx.commit().await.map_err(|e| e.to_string())?;
            return Ok(key);
        }

        let existing_sess: Option<(String,)> = sqlx::query_as(
            "SELECT api_key FROM agency_accounts WHERE checkout_session_id = ?1 AND checkout_session_id != '' LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        if let Some((key,)) = existing_sess {
            tx.commit().await.map_err(|e| e.to_string())?;
            return Ok(key);
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        let clean_cust = stripe_customer_id.trim();
        let clean_email = email.trim().to_ascii_lowercase();
        let usable_email = !clean_email.is_empty()
            && clean_email.contains('@')
            && clean_email != "cliente@mallen.lat";

        // 2. Buscar cuenta existente para recarga / renovación (aprovechando índices parciales)
        let mut existing_acc: Option<(String, String, i64)> = None;
        if !clean_cust.is_empty() {
            existing_acc = sqlx::query_as(
                "SELECT api_key, plan, trial_expires_at FROM agency_accounts WHERE stripe_customer_id = ?1 AND stripe_customer_id != '' ORDER BY active DESC, created_at DESC LIMIT 1",
            )
            .bind(clean_cust)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
        if existing_acc.is_none() && usable_email {
            existing_acc = sqlx::query_as(
                "SELECT api_key, plan, trial_expires_at FROM agency_accounts WHERE LOWER(TRIM(email)) = ?1 AND email != '' ORDER BY active DESC, created_at DESC LIMIT 1",
            )
            .bind(&clean_email)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }

        if let Some((existing_key, current_plan, current_expires)) = existing_acc {
            let is_single_topup = plan == "credito_individual";
            let target_plan = if is_single_topup && !current_plan.trim().is_empty() {
                current_plan.as_str()
            } else {
                plan
            };
            let new_expires = if is_single_topup {
                if current_expires > now {
                    current_expires
                } else {
                    now + validity_days * 86400
                }
            } else {
                current_expires.max(now) + validity_days * 86400
            };

            sqlx::query(
                "UPDATE agency_accounts SET credits_remaining = MAX(0, credits_remaining) + ?1, trial_expires_at = ?2, plan = ?3, active = 1, stripe_customer_id = CASE WHEN ?4 != '' THEN ?4 ELSE stripe_customer_id END, checkout_session_id = ?5, sales_rep = CASE WHEN sales_rep = '' AND ?6 != '' THEN ?6 ELSE sales_rep END WHERE api_key = ?7",
            )
            .bind(credits)
            .bind(new_expires)
            .bind(target_plan)
            .bind(clean_cust)
            .bind(session_id)
            .bind(&clean_rep)
            .bind(&existing_key)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

            sqlx::query(
                "INSERT INTO agency_credit_ledger (session_id, api_key, plan, credits_added, validity_days, is_renewal, sales_rep) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
            )
            .bind(session_id)
            .bind(&existing_key)
            .bind(plan)
            .bind(credits)
            .bind(validity_days)
            .bind(&clean_rep)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;

            tx.commit().await.map_err(|e| e.to_string())?;
            return Ok(existing_key);
        }

        // 3. Alta de cuenta nueva (entropía obligatoria)
        let mut rnd = [0u8; 12];
        {
            use std::io::Read;
            let mut f = std::fs::File::open("/dev/urandom")
                .map_err(|e| format!("Error abriendo /dev/urandom: {}", e))?;
            f.read_exact(&mut rnd)
                .map_err(|e| format!("Error leyendo entropía de /dev/urandom: {}", e))?;
        }
        let hex: String = rnd.iter().map(|b| format!("{:02X}", b)).collect();
        let api_key = format!("MALLEN-CORE-{}", hex);
        let expires = now + validity_days * 86400;

        sqlx::query(
            "INSERT INTO agency_accounts (api_key, partner_name, email, plan, credits_remaining, trial_expires_at, active, color_primario_hex, logo_path, stripe_customer_id, checkout_session_id, sales_rep) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, '#0f172a', '', ?7, ?8, ?9)",
        )
        .bind(&api_key)
        .bind(partner_name)
        .bind(if usable_email { clean_email.as_str() } else { email.trim() })
        .bind(plan)
        .bind(credits)
        .bind(expires)
        .bind(clean_cust)
        .bind(session_id)
        .bind(&clean_rep)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        sqlx::query(
            "INSERT INTO agency_credit_ledger (session_id, api_key, plan, credits_added, validity_days, is_renewal, sales_rep) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
        )
        .bind(session_id)
        .bind(&api_key)
        .bind(plan)
        .bind(credits)
        .bind(validity_days)
        .bind(&clean_rep)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(api_key)
    }

    pub async fn update_agency_branding(
        &self,
        api_key: &str,
        partner_name: &str,
        color_primario_hex: &str,
        clear_logo: bool,
    ) -> Result<u64, String> {
        let clean_color = sanitize_hex_color(color_primario_hex);
        let res = if clear_logo {
            sqlx::query(
                "UPDATE agency_accounts SET partner_name = ?1, color_primario_hex = ?2, logo_path = '' WHERE api_key = ?3 AND active = 1",
            )
            .bind(partner_name)
            .bind(&clean_color)
            .bind(api_key)
            .execute(&self.pool)
            .await
        } else {
            sqlx::query(
                "UPDATE agency_accounts SET partner_name = ?1, color_primario_hex = ?2 WHERE api_key = ?3 AND active = 1",
            )
            .bind(partner_name)
            .bind(&clean_color)
            .bind(api_key)
            .execute(&self.pool)
            .await
        };
        res.map(|r| r.rows_affected()).map_err(|e| e.to_string())
    }

    pub async fn update_agency_logo(
        &self,
        api_key: &str,
        logo_filename: &str,
    ) -> Result<u64, String> {
        let clean_logo = sanitize_logo_filename(logo_filename);
        sqlx::query(
            "UPDATE agency_accounts SET logo_path = ?1 WHERE api_key = ?2 AND active = 1",
        )
        .bind(&clean_logo)
        .bind(api_key)
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected())
        .map_err(|e| e.to_string())
    }

    pub async fn is_backup_email_sent(&self, session_id: &str) -> Result<bool, String> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT backup_email_sent_at FROM agency_credit_ledger WHERE session_id = ?1 LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(row.map(|(s,)| !s.trim().is_empty()).unwrap_or(false))
    }

    pub async fn mark_backup_email_sent(&self, session_id: &str, sent_at: &str) -> Result<u64, String> {
        sqlx::query(
            "UPDATE agency_credit_ledger SET backup_email_sent_at = ?1 WHERE session_id = ?2",
        )
        .bind(sent_at)
        .bind(session_id)
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected())
        .map_err(|e| e.to_string())
    }

    pub async fn get_agency_by_session(
        &self,
        session_id: &str,
    ) -> Result<Option<(String, String, i64)>, String> {
        let from_ledger: Option<(String, String, i64)> = sqlx::query_as(
            "SELECT a.api_key, a.plan, a.credits_remaining              FROM agency_credit_ledger l              INNER JOIN agency_accounts a ON a.api_key = l.api_key              WHERE l.session_id = ?1              LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;

        if from_ledger.is_some() {
            return Ok(from_ledger);
        }

        sqlx::query_as(
            "SELECT api_key, plan, credits_remaining FROM agency_accounts WHERE checkout_session_id = ?1 AND checkout_session_id != '' LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    pub async fn rotate_agency_session(&self, api_key: &str) -> Result<String, String> {
        let mut buf = [0u8; 16];
        {
            use std::io::Read as _;
            let mut f = std::fs::File::open("/dev/urandom").map_err(|e| e.to_string())?;
            f.read_exact(&mut buf).map_err(|e| e.to_string())?;
        }
        let token: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
        sqlx::query(
            "UPDATE agency_accounts SET active_session_token = ?1 WHERE api_key = ?2 AND active = 1",
        )
        .bind(&token)
        .bind(api_key.trim())
        .execute(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        Ok(token)
    }

    pub async fn verify_agency_session(
        &self,
        api_key: &str,
        session_token: &str,
    ) -> Result<bool, String> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT COALESCE(active_session_token, '') FROM agency_accounts WHERE api_key = ?1 AND active = 1 LIMIT 1",
        )
        .bind(api_key.trim())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let Some((stored,)) = row else {
            return Ok(false);
        };
        let stored_trim = stored.trim();
        if stored_trim.is_empty() {
            return Ok(true);
        }
        Ok(stored_trim == session_token.trim())
    }

    pub async fn get_agency_account(
        &self,
        api_key: &str,
    ) -> Result<Option<AgencyAccount>, sqlx::Error> {
        let key = api_key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT api_key,
                    COALESCE(partner_name, '') AS partner_name,
                    COALESCE(email, '') AS email,
                    COALESCE(plan, 'trial_30d') AS plan,
                    COALESCE(credits_remaining, 0) AS credits_remaining,
                    COALESCE(trial_expires_at, 0) AS trial_expires_at,
                    COALESCE(active, 0) AS active,
                    COALESCE(color_primario_hex, '#0b132b') AS color_primario_hex,
                    COALESCE(logo_path, '') AS logo_path,
                    COALESCE(stripe_customer_id, '') AS stripe_customer_id
             FROM agency_accounts WHERE api_key = ?1 LIMIT 1",
        )
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| AgencyAccount {
            api_key: r.try_get::<String, _>("api_key").unwrap_or_default(),
            partner_name: r.try_get::<String, _>("partner_name").unwrap_or_default(),
            email: r.try_get::<String, _>("email").unwrap_or_default(),
            plan: r.try_get::<String, _>("plan").unwrap_or_default(),
            credits_remaining: r.try_get::<i64, _>("credits_remaining").unwrap_or(0),
            trial_expires_at: r.try_get::<i64, _>("trial_expires_at").unwrap_or(0),
            active: r.try_get::<i64, _>("active").unwrap_or(0) != 0,
            color_primario_hex: sanitize_hex_color(&r.try_get::<String, _>("color_primario_hex").unwrap_or_default()),
            logo_path: sanitize_logo_filename(&r.try_get::<String, _>("logo_path").unwrap_or_default()),
            stripe_customer_id: r.try_get::<String, _>("stripe_customer_id").unwrap_or_default(),
        }))
    }

    pub async fn check_agency_access(
        &self,
        api_key: &str,
        tax_id: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let key = api_key.trim();
        let clean_tax = tax_id.trim().to_uppercase();
        if key.is_empty() || clean_tax.is_empty() {
            return Ok(None);
        }
        let Some(acc) = self.get_agency_account(key).await? else {
            return Ok(None);
        };
        let now_ts = Utc::now().timestamp();
        if !acc.active || acc.trial_expires_at < now_ts {
            return Ok(None);
        }

        let existing = sqlx::query(
            "SELECT 1 FROM agency_jobs WHERE api_key = ?1 AND tax_id = ?2 LIMIT 1",
        )
        .bind(key)
        .bind(&clean_tax)
        .fetch_optional(&self.pool)
        .await?;

        if existing.is_some() || acc.credits_remaining > 0 {
            return Ok(Some(acc.partner_name));
        }
        Ok(None)
    }

    pub async fn commit_agency_credit(
        &self,
        api_key: &str,
        tax_id: &str,
    ) -> Result<bool, sqlx::Error> {
        let key = api_key.trim();
        let clean_tax = tax_id.trim().to_uppercase();
        if key.is_empty() || clean_tax.is_empty() {
            return Ok(false);
        }

        let mut tx = self.pool.begin().await?;

        let existing = sqlx::query(
            "SELECT 1 FROM agency_jobs WHERE api_key = ?1 AND tax_id = ?2 LIMIT 1",
        )
        .bind(key)
        .bind(&clean_tax)
        .fetch_optional(&mut *tx)
        .await?;

        if existing.is_some() {
            tx.commit().await?;
            return Ok(true);
        }

        let now_ts = Utc::now().timestamp();
        let upd = sqlx::query(
            "UPDATE agency_accounts
             SET credits_remaining = credits_remaining - 1
             WHERE api_key = ?1
               AND COALESCE(credits_remaining, 0) > 0
               AND COALESCE(active, 0) != 0
               AND COALESCE(trial_expires_at, 0) >= ?2",
        )
        .bind(key)
        .bind(now_ts)
        .execute(&mut *tx)
        .await?;

        if upd.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(false);
        }

        sqlx::query(
            "INSERT OR IGNORE INTO agency_jobs (api_key, tax_id) VALUES (?1, ?2)",
        )
        .bind(key)
        .bind(&clean_tax)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(true)
    }

    pub async fn list_agency_jobs(
        &self,
        api_key: &str,
    ) -> Result<Vec<(String, i64)>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT tax_id, COALESCE(created_at, 0) AS created_at
             FROM agency_jobs
             WHERE api_key = ?1 ORDER BY created_at DESC LIMIT 50",
        )
        .bind(api_key.trim())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.try_get::<String, _>("tax_id").unwrap_or_default(),
                    r.try_get::<i64, _>("created_at").unwrap_or(0),
                )
            })
            .collect())
    }
}

#[cfg(test)]
mod agency_branding_tests {
    use super::{sanitize_hex_color, sanitize_logo_filename};

    #[test]
    fn test_sanitize_hex_color() {
        assert_eq!(sanitize_hex_color("#1A2b3C"), "#1a2b3c");
        assert_eq!(sanitize_hex_color(" #0b132b "), "#0b132b");
        assert_eq!(sanitize_hex_color("red; background:url(x)"), "#0b132b");
        assert_eq!(sanitize_hex_color("#123"), "#0b132b");
    }

    #[test]
    fn test_sanitize_logo_filename() {
        assert_eq!(sanitize_logo_filename("despacho_01.png"), "despacho_01.png");
        assert_eq!(sanitize_logo_filename("../etc/passwd.png"), "");
        assert_eq!(sanitize_logo_filename("/abs/path.png"), "");
        assert_eq!(sanitize_logo_filename("logo.svg"), "");
        assert_eq!(sanitize_logo_filename("logo con espacios.png"), "");
    }
}
