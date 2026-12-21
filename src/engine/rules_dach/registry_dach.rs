use reqwest::Client;
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Clone, Default, Serialize)]
pub struct DachCompanyInfo {
    pub source: String,
    pub registry_verified: bool,
    pub company_name: Option<String>,
    pub address: Option<String>,
    pub legal_seat: Option<String>,
    pub tax_id_normalized: String,
}

fn clean_vies_field(val: Option<&str>) -> Option<String> {
    val.map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "---" && *s != "N/A")
        .map(|s| s.replace('\n', ", "))
}

pub async fn enrich_dach_company(
    client: &Client,
    jurisdiction: &str,
    raw_tax_id: &str,
) -> DachCompanyInfo {
    let jur = jurisdiction.trim().to_uppercase();
    let clean_tax = raw_tax_id.trim().to_uppercase();

    let mut info = DachCompanyInfo {
        source: "FORMAT_ONLY".to_string(),
        registry_verified: false,
        company_name: None,
        address: None,
        legal_seat: None,
        tax_id_normalized: clean_tax.clone(),
    };

    if jur == "CH" {
        let uid_compact: String = clean_tax
            .replace("MWST", "")
            .replace("TVA", "")
            .replace("IVA", "")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        if uid_compact.len() == 12
            && uid_compact.starts_with("CHE")
            && uid_compact[3..].chars().all(|c| c.is_ascii_digit())
        {
            let zefix_user = std::env::var("ZEFIX_USER").unwrap_or_default();
            let zefix_pass = std::env::var("ZEFIX_PASS").unwrap_or_default();
            if !zefix_user.trim().is_empty() && !zefix_pass.trim().is_empty() {
                let url = format!(
                    "https://www.zefix.admin.ch/ZefixPublicREST/api/v1/company/uid/{}",
                    uid_compact
                );
                if let Ok(resp) = client
                    .get(&url)
                    .basic_auth(zefix_user.trim(), Some(zefix_pass.trim()))
                    .header("Accept", "application/json")
                    .timeout(Duration::from_secs(3))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(json) = resp.json::<serde_json::Value>().await {
                            let entry = json.as_array().and_then(|arr| arr.first()).unwrap_or(&json);
                            let name = entry
                                .get("name")
                                .and_then(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            let seat = entry
                                .get("legalSeat")
                                .and_then(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            if name.is_some() {
                                info.source = "ZEFIX_CH".to_string();
                                info.registry_verified = true;
                                info.company_name = name;
                                info.legal_seat = seat.clone();
                                info.address = seat.map(|s| format!("{}, Schweiz", s));
                            }
                        }
                    }
                }
            }
        }
        return info;
    }

    if jur == "DE" || jur == "AT" {
        let suffix: String = clean_tax
            .strip_prefix(&jur)
            .unwrap_or("")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();

        let valid_format = if jur == "DE" {
            suffix.len() == 9 && suffix.chars().all(|c| c.is_ascii_digit())
        } else {
            suffix.len() == 9
                && suffix.starts_with('U')
                && suffix[1..].chars().all(|c| c.is_ascii_digit())
        };

        if valid_format {
            let url = format!(
                "https://ec.europa.eu/taxation_customs/vies/rest-api/ms/{}/vat/{}",
                jur, suffix
            );
            if let Ok(resp) = client
                .get(&url)
                .header("Accept", "application/json")
                .timeout(Duration::from_secs(3))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        let is_valid = json.get("isValid").and_then(|v| v.as_bool()).unwrap_or(false);
                        info.source = "VIES_EU".to_string();
                        info.registry_verified = is_valid;
                        if is_valid {
                            info.company_name =
                                clean_vies_field(json.get("name").and_then(|v| v.as_str()));
                            info.address =
                                clean_vies_field(json.get("address").and_then(|v| v.as_str()));
                        }
                    }
                }
            }
        }
    }

    info
}
