//! Pasarela de pagos Stripe con activación obligatoria de 3D Secure, verificación criptográfica
//! de Webhooks (`Stripe-Signature` HMAC-SHA256) y Armadura Automatizada contra Contracargos (Chargebacks).

use crate::engine::models::LegalAcceptanceMetadata;
use hmac::{Hmac, Mac};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckoutSession {
    pub checkout_url: String,
    pub session_id: String,
}

/// Evidencia estructurada lista para inyectarse automáticamente en la API de Disputas de Stripe
/// (`POST /v1/disputes/:id`) en caso de intento de contracargo por "compra no reconocida".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChargebackDefenseEvidence {
    pub customer_purchase_ip: String,
    pub access_activity_log: String,
    pub refund_policy_disclosure: String,
    pub uncategorized_text: String,
}

/// Crea una sesión de Stripe Checkout exigiendo 3D Secure y anclando el RFC y Hash del Disclaimer en `metadata`.
/// Si no hay `STRIPE_SECRET_KEY` configurada en el entorno, opera en modo simulación seguro.
pub async fn create_checkout_session(
    client: &Client,
    prospect_id: &str,
    amount_mxn: u32,
) -> Result<CheckoutSession, String> {
    create_checkout_session_with_meta(client, prospect_id, amount_mxn, None, None).await
}

pub async fn create_checkout_session_for_plan(
    client: &Client,
    prospect_id: &str,
    amount_mxn: u32,
    plan_id: &str,
    sales_rep: Option<&str>,
) -> Result<CheckoutSession, String> {
    create_checkout_session_internal(client, prospect_id, amount_mxn, None, None, None, Some(plan_id), sales_rep).await
}

pub async fn create_checkout_session_with_meta(
    client: &Client,
    prospect_id: &str,
    amount_mxn: u32,
    emp_count: Option<u32>,
    snapshot_hash: Option<&str>,
) -> Result<CheckoutSession, String> {
    create_checkout_session_with_coupon(client, prospect_id, amount_mxn, emp_count, snapshot_hash, None).await
}

pub async fn create_checkout_session_with_coupon(
    client: &Client,
    prospect_id: &str,
    amount_mxn: u32,
    emp_count: Option<u32>,
    snapshot_hash: Option<&str>,
    coupon_code: Option<&str>,
) -> Result<CheckoutSession, String> {
    create_checkout_session_internal(client, prospect_id, amount_mxn, emp_count, snapshot_hash, coupon_code, None, None).await
}

async fn create_checkout_session_internal(
    client: &Client,
    prospect_id: &str,
    amount_mxn: u32,
    emp_count: Option<u32>,
    snapshot_hash: Option<&str>,
    coupon_code: Option<&str>,
    plan_id: Option<&str>,
    sales_rep: Option<&str>,
) -> Result<CheckoutSession, String> {
    let secret_key = std::env::var("STRIPE_SECRET_KEY").unwrap_or_default();
    let base_url = std::env::var("MALLEN_BASE_URL").unwrap_or_else(|_| "https://mallen.lat".to_string());

    if secret_key.trim().is_empty() || secret_key.starts_with("sk_test_mock") {
        let mock_url = format!("{}/checkout?session_id=cs_live_sim_{}&ref={}", base_url, prospect_id, prospect_id);
        return Ok(CheckoutSession {
            checkout_url: mock_url,
            session_id: format!("cs_live_sim_{}", prospect_id),
        });
    }

    let amount_centavos = (amount_mxn.max(100) as u64) * 100;
    let mut params = vec![
        ("mode", "payment".to_string()),
        ("locale", "es-419".to_string()),
        ("success_url", if prospect_id.starts_with("CREDITO_INDIVIDUAL") || prospect_id.starts_with("PLAN_MENSUAL") || prospect_id.starts_with("PLAN_TRIMESTRAL") || prospect_id.starts_with("DESPACHO_ANUAL") {
            format!("{}/activacion.html?paid=1&ref={}&session_id={{CHECKOUT_SESSION_ID}}", base_url, prospect_id)
        } else {
            format!("{}/dashboard.html?paid=1&ref={}", base_url, prospect_id)
        }),
        ("cancel_url", if prospect_id.starts_with("CREDITO_INDIVIDUAL") || prospect_id.starts_with("PLAN_MENSUAL") || prospect_id.starts_with("PLAN_TRIMESTRAL") || prospect_id.starts_with("DESPACHO_ANUAL") {
            format!("{}/despachos.html?canceled=1&ref={}", base_url, prospect_id)
        } else {
            format!("{}/?canceled=1&ref={}", base_url, prospect_id)
        }),
        ("client_reference_id", prospect_id.to_string()),
        ("metadata[tax_id]", prospect_id.to_string()),
        ("payment_method_options[card][request_three_d_secure]", "any".to_string()),
        ("payment_method_options[card][installments][enabled]", "true".to_string()),
        ("line_items[0][price_data][currency]", "mxn".to_string()),
        ("line_items[0][price_data][unit_amount]", amount_centavos.to_string()),
        (
            "line_items[0][price_data][product_data][name]",
            format!("Dictamen Pericial + Kit de Blindaje Legal 360° ({})", prospect_id),
        ),
        ("line_items[0][quantity]", "1".to_string()),
    ];
    if let Some(pid) = plan_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 64 && !s.chars().any(|c| c.is_control()))
    {
        params.push(("metadata[plan_id]", pid.to_string()));
        params.push(("metadata[expected_amount_mxn]", amount_mxn.max(100).to_string()));
        if let Some(raw_rep) = sales_rep {
            let clean_rep: String = raw_rep
                .trim()
                .to_ascii_uppercase()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(32)
                .collect();
            if clean_rep.len() >= 2 {
                params.push(("metadata[sales_rep]", clean_rep));
            }
        }
    }
    if let Some(n) = emp_count.filter(|&v| (1..=50000).contains(&v)) {
        params.push(("metadata[emp_count]", n.to_string()));
    }
    if let Some(h) = snapshot_hash
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 200 && !s.chars().any(|c| c.is_control()))
    {
        params.push(("metadata[snapshot_hash]", h.to_string()));
    }
    if let Some(c) = coupon_code
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 64 && !s.chars().any(|ch| ch.is_control()))
    {
        params.push(("metadata[coupon_code]", c.to_ascii_uppercase()));
        params.push(("metadata[charged_amount_mxn]", amount_mxn.max(100).to_string()));
    }

    let resp = client
        .post("https://api.stripe.com/v1/checkout/sessions")
        .bearer_auth(secret_key)
        .form(&params)
        .send()
        .await
        .map_err(|e| format!("Error de red con Stripe: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Stripe API devolvió estatus {}", resp.status()));
    }

    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("Error parseando respuesta de Stripe: {}", e))?;

    let session_id = json["id"].as_str().unwrap_or("cs_unknown").to_string();
    let checkout_url = json["url"]
        .as_str()
        .unwrap_or(&format!("{}/checkout", base_url))
        .to_string();

    Ok(CheckoutSession {
        checkout_url,
        session_id,
    })
}

/// Verifica en tiempo real ante la API de Stripe si la sesión fue pagada (`payment_status == "paid"`).
pub async fn create_checkout_session_dach(
    client: &Client,
    prospect_id: &str,
    jurisdiction: &str,
    locale: &str,
    amount_units: u32,
    emp_count: Option<u32>,
) -> Result<CheckoutSession, String> {
    let secret_key = std::env::var("STRIPE_SECRET_KEY").unwrap_or_default();
    let base_url = std::env::var("MALLEN_BASE_URL").unwrap_or_else(|_| "https://mallen.lat".to_string());
    let jur_upper = jurisdiction.trim().to_uppercase();
    let jur_lower = jur_upper.to_lowercase();
    let currency = if jur_upper == "CH" { "chf" } else { "eur" };

    if secret_key.trim().is_empty() || secret_key.starts_with("sk_test_mock") {
        let mock_url = format!(
            "{}/region/{}?session_id=cs_live_sim_{}&ref={}&jurisdiction={}",
            base_url, jur_lower, prospect_id, prospect_id, jur_upper
        );
        return Ok(CheckoutSession {
            checkout_url: mock_url,
            session_id: format!("cs_live_sim_{}_{}", jur_lower, prospect_id),
        });
    }

    let stripe_locale = if locale.starts_with("fr") {
        "fr"
    } else if locale.starts_with("it") {
        "it"
    } else if locale.starts_with("en") {
        "en"
    } else {
        "de"
    };

    let amount_cents = (amount_units.max(10) as u64) * 100;
    let mut params = vec![
        ("mode", "payment".to_string()),
        ("locale", stripe_locale.to_string()),
        ("success_url", format!("{}/region/{}?paid=1&ref={}&jurisdiction={}&session_id={{CHECKOUT_SESSION_ID}}", base_url, jur_lower, prospect_id, jur_upper)),
        ("cancel_url", format!("{}/region/{}?canceled=1&ref={}", base_url, jur_lower, prospect_id)),
        ("client_reference_id", prospect_id.to_string()),
        ("metadata[tax_id]", prospect_id.to_string()),
        ("metadata[jurisdiction]", jur_upper.clone()),
        ("metadata[currency]", currency.to_uppercase()),
        ("payment_method_options[card][request_three_d_secure]", "any".to_string()),
        ("line_items[0][price_data][currency]", currency.to_string()),
        ("line_items[0][price_data][unit_amount]", amount_cents.to_string()),
        (
            "line_items[0][price_data][product_data][name]",
            format!("360° Compliance-Paket {} ({})", jur_upper, prospect_id),
        ),
        ("line_items[0][quantity]", "1".to_string()),
    ];
    if let Some(n) = emp_count.filter(|&v| (1..=50000).contains(&v)) {
        params.push(("metadata[emp_count]", n.to_string()));
    }

    let resp = client
        .post("https://api.stripe.com/v1/checkout/sessions")
        .bearer_auth(secret_key)
        .form(&params)
        .send()
        .await
        .map_err(|e| format!("Error de red con Stripe (DACH): {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Stripe API (DACH) devolvió estatus {}", resp.status()));
    }

    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("JSON inválido de Stripe (DACH): {}", e))?;

    let checkout_url = json["url"]
        .as_str()
        .ok_or_else(|| "Stripe (DACH) no devolvió checkout_url".to_string())?
        .to_string();
    let session_id = json["id"]
        .as_str()
        .unwrap_or("cs_dach_unknown")
        .to_string();

    Ok(CheckoutSession {
        checkout_url,
        session_id,
    })
}

pub async fn verify_payment_status(client: &Client, session_id: &str) -> bool {
    let secret_key_env = std::env::var("STRIPE_SECRET_KEY").unwrap_or_default();
    let is_mock_env = secret_key_env.trim().is_empty() || secret_key_env.starts_with("sk_test_mock");
    if is_mock_env && (session_id.starts_with("cs_live_sim_") || session_id.starts_with("cs_test_")) {
        return true;
    }

    let Ok(secret_key) = std::env::var("STRIPE_SECRET_KEY") else {
        return false;
    };
    if secret_key.trim().is_empty() {
        return false;
    }

    let url = format!("https://api.stripe.com/v1/checkout/sessions/{}", session_id);
    if let Ok(resp) = client.get(&url).bearer_auth(secret_key).send().await {
        if let Ok(json) = resp.json::<serde_json::Value>().await {
            return json["payment_status"].as_str() == Some("paid");
        }
    }
    false
}

pub struct StripeDisputeGuard;

impl StripeDisputeGuard {
    /// Verifica criptográficamente la cabecera `Stripe-Signature` (`t=...,v1=...`) usando HMAC-SHA256
    /// para impedir que atacantes falsifiquen webhooks de pago exitoso.
    pub fn verify_webhook_signature(
        payload_body: &str,
        sig_header: &str,
        webhook_secret: &str,
    ) -> bool {
        let mut timestamp = "";
        let mut v1_sig = "";

        for part in sig_header.split(',') {
            let mut kv = part.trim().splitn(2, '=');
            match (kv.next(), kv.next()) {
                (Some("t"), Some(val)) => timestamp = val,
                (Some("v1"), Some(val)) => v1_sig = val,
                _ => {}
            }
        }

        if timestamp.is_empty() || v1_sig.is_empty() {
            return false;
        }

        let signed_payload = format!("{}.{}", timestamp, payload_body);
        let Ok(mut mac) = HmacSha256::new_from_slice(webhook_secret.as_bytes()) else {
            return false;
        };
        mac.update(signed_payload.as_bytes());
        let expected_hex = hex::encode(mac.finalize().into_bytes());

        if !expected_hex.eq_ignore_ascii_case(v1_sig) {
            return false;
        }

        // Tolerancia anti-replay estándar de Stripe: +/- 300 segundos (fail-closed)
        let Ok(ts_i64) = timestamp.trim().parse::<i64>() else {
            return false;
        };
        let Ok(dur) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
            return false;
        };
        let now_i64 = dur.as_secs() as i64;
        if now_i64.saturating_sub(ts_i64).saturating_abs() > 300 {
            eprintln!("[STRIPE] Webhook autenticado rechazado: timestamp fuera de ventana (+/-300s)");
            return false;
        }

        true
    }

    /// Calcula el hash SHA-256 inmutable del texto del Disclaimer Pericial aceptado en el Checkout.
    pub fn compute_disclaimer_hash() -> String {
        let disclaimer_canonical = "MALLEN_DISCLAIMER_V2026: Auditoria tecnologica OSINT basada en datos publicos. La implementacion fisica de los Kits Legales corresponde al Representante Legal. Producto digital personalizado sin reembolso tras emision de sello SHA-256.";
        let mut hasher = Sha256::new();
        hasher.update(disclaimer_canonical.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// Construye el paquete probatorio Anti-Chargeback listo para enviarse a Stripe Radar/Disputes.
    pub fn build_dispute_armor(
        tax_id: &str,
        audit_hash: &str,
        meta: &LegalAcceptanceMetadata,
    ) -> ChargebackDefenseEvidence {
        ChargebackDefenseEvidence {
            customer_purchase_ip: meta.client_ip.clone(),
            access_activity_log: format!(
                "Timestamp UTC: {} | IP: {} | User-Agent: {} | 3DS: {:?} | Paquete ZIP compilado y sellado con SHA-256: {} para RFC: {}",
                meta.accepted_at_utc,
                meta.client_ip,
                meta.user_agent,
                meta.three_d_secure_status,
                audit_hash,
                tax_id
            ),
            refund_policy_disclosure: format!(
                "Aceptación criptográfica previa al pago (Hash Disclaimer SHA-256: {}). El cliente consintió expresamente que al tratarse de un expediente pericial y criptográfico compilado a la medida del RFC {}, la generación del sello constituye consumo definitivo del servicio.",
                meta.disclaimer_sha256, tax_id
            ),
            uncategorized_text: format!(
                "Evidencia verificable públicamente en https://mallen.lat/verify/{}?rfc={}",
                audit_hash, tax_id
            ),
        }
    }
}
