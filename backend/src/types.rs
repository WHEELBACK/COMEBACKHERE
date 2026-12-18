use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvoiceStatus {
    Pending,
    Paid,
    Expired,
    Cancelled,
    RefundRequested,
    Released,
}

impl InvoiceStatus {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Pending),
            1 => Some(Self::Paid),
            2 => Some(Self::Expired),
            3 => Some(Self::Cancelled),
            4 => Some(Self::RefundRequested),
            5 => Some(Self::Released),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct InvoiceResponse {
    pub id: u64,
    pub merchant: String,
    pub payer: Option<String>,
    pub token: Option<String>,
    pub amount_usdc: u64,
    pub gross_usdc: u64,
    pub status: InvoiceStatus,
    pub due_date: u64,
    pub paid_at: Option<u64>,
    pub created_at: Option<u64>,
}

/// Request body for POST /invoices (create)
///
/// Amounts are expressed as u64 to preserve precision for large token quantities.
/// JSON parsers handle u64 safely without precision loss (u64 max ~18.4e18, safe in JSON).
/// For amounts with decimal places, include all decimals in the integer representation
/// (e.g., USDC amount of 100.50 USD is represented as 100_500_000 stroops for 6 decimals).
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CreateInvoiceRequest {
    /// The Stellar public key of the merchant creating the invoice (G…).
    pub merchant: String,
    /// Token identifier (e.g. "USDC").
    pub token: String,
    /// Invoice amount in stroops / smallest unit. Must be > 0.
    pub amount_usdc: u64,
    /// Gross amount including fees, in stroops. Must be > 0 and >= amount_usdc.
    pub gross_usdc: u64,
    /// Seconds from now until the invoice expires.
    pub expires_in_seconds: u64,
    /// Signed XDR transaction envelope (base64) invoking `create_invoice`.
    pub signed_xdr: String,
}

/// Response body for POST /invoices (create)
#[derive(Debug, Serialize, ToSchema)]
pub struct CreateInvoiceResponse {
    pub invoice_id: u64,
    pub status: InvoiceStatus,
    pub transaction_hash: String,
}

/// Request body for POST /invoices/:id/pay
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayRequest {
    /// The Stellar public key of the payer (G…).
    pub payer: String,
    /// Signed XDR transaction envelope (base64).
    pub signed_xdr: String,
}

/// Response body for POST /invoices/:id/pay
#[derive(Debug, Serialize, ToSchema)]
pub struct PayResponse {
    pub status: InvoiceStatus,
    pub transaction_hash: String,
}

/// Request body for POST /invoices/:id/cancel
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CancelRequest {
    /// The Stellar public key of the merchant (G…).
    pub merchant: String,
    /// Signed XDR transaction envelope (base64).
    pub signed_xdr: String,
}

/// Response body for POST /invoices/:id/cancel
#[derive(Debug, Serialize, ToSchema)]
pub struct CancelResponse {
    pub status: InvoiceStatus,
    pub transaction_hash: String,
}

/// Request body for POST /invoices/:id/refund
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RefundRequest {
    /// The Stellar public key of the payer/customer (G…).
    pub payer: String,
    /// Signed XDR transaction envelope (base64).
    pub signed_xdr: String,
}

/// Response body for POST /invoices/:id/refund
#[derive(Debug, Serialize, ToSchema)]
pub struct RefundResponse {
    pub status: InvoiceStatus,
    pub transaction_hash: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ErrorResponse {
    pub error: String,
    pub code: Option<u32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Healthy,
    Degraded,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DependencyHealth {
    pub status: HealthStatus,
    pub detail: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RpcHealthResponse {
    pub status: HealthStatus,
    pub dependencies: std::collections::BTreeMap<String, DependencyHealth>,
}

#[derive(Debug, Serialize)]
pub struct RpcRequest {
    pub jsonrpc: &'static str,
    pub id: u32,
    pub method: &'static str,
    pub params: serde_json::Value,
}

#[derive(Debug, Deserialize)]
pub struct RpcResponse {
    pub result: Option<serde_json::Value>,
    pub error: Option<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_u32_maps_every_known_status() {
        assert!(matches!(
            InvoiceStatus::from_u32(0),
            Some(InvoiceStatus::Pending)
        ));
        assert!(matches!(
            InvoiceStatus::from_u32(1),
            Some(InvoiceStatus::Paid)
        ));
        assert!(matches!(
            InvoiceStatus::from_u32(2),
            Some(InvoiceStatus::Expired)
        ));
        assert!(matches!(
            InvoiceStatus::from_u32(3),
            Some(InvoiceStatus::Cancelled)
        ));
        assert!(matches!(
            InvoiceStatus::from_u32(4),
            Some(InvoiceStatus::RefundRequested)
        ));
        assert!(matches!(
            InvoiceStatus::from_u32(5),
            Some(InvoiceStatus::Released)
        ));
    }

    #[test]
    fn from_u32_rejects_out_of_range_values() {
        assert!(InvoiceStatus::from_u32(6).is_none());
        assert!(InvoiceStatus::from_u32(7).is_none());
        assert!(InvoiceStatus::from_u32(u32::MAX).is_none());
    }

    #[test]
    fn invoice_status_serializes_as_snake_case() {
        let cases = [
            (InvoiceStatus::Pending, "\"pending\""),
            (InvoiceStatus::Paid, "\"paid\""),
            (InvoiceStatus::Expired, "\"expired\""),
            (InvoiceStatus::Cancelled, "\"cancelled\""),
            (InvoiceStatus::RefundRequested, "\"refund_requested\""),
            (InvoiceStatus::Released, "\"released\""),
        ];

        for (status, expected) in cases {
            assert_eq!(serde_json::to_string(&status).unwrap(), expected);
        }
    }

    #[test]
    fn invoice_status_deserializes_snake_case_and_rejects_invalid_values() {
        let parsed: InvoiceStatus = serde_json::from_str("\"refund_requested\"").unwrap();
        assert!(matches!(parsed, InvoiceStatus::RefundRequested));

        // Rename-all is snake_case, so PascalCase and unknown values are rejected.
        assert!(serde_json::from_str::<InvoiceStatus>("\"Pending\"").is_err());
        assert!(serde_json::from_str::<InvoiceStatus>("\"unknown\"").is_err());
        assert!(serde_json::from_str::<InvoiceStatus>("\"\"").is_err());
        assert!(serde_json::from_str::<InvoiceStatus>("0").is_err());
        assert!(serde_json::from_str::<InvoiceStatus>("null").is_err());
    }

    #[test]
    fn invoice_status_round_trips_through_json() {
        for raw in 0..=5u32 {
            let status = InvoiceStatus::from_u32(raw).expect("known status");
            let encoded = serde_json::to_string(&status).unwrap();
            let decoded: InvoiceStatus = serde_json::from_str(&encoded).unwrap();
            assert_eq!(
                serde_json::to_string(&decoded).unwrap(),
                encoded,
                "round-trip mismatch for raw status {raw}"
            );
        }
    }

    #[test]
    fn invoice_response_serializes_all_fields() {
        let response = InvoiceResponse {
            id: 42,
            merchant: "GMERCHANT".to_string(),
            payer: Some("GPAYER".to_string()),
            token: Some("USDC".to_string()),
            amount_usdc: 100_500_000,
            gross_usdc: 101_000_000,
            status: InvoiceStatus::Paid,
            due_date: 1_700_000_000,
            paid_at: Some(1_699_999_000),
            created_at: Some(1_699_998_000),
        };

        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "id": 42,
                "merchant": "GMERCHANT",
                "payer": "GPAYER",
                "token": "USDC",
                "amount_usdc": 100_500_000,
                "gross_usdc": 101_000_000,
                "status": "paid",
                "due_date": 1_700_000_000,
                "paid_at": 1_699_999_000,
                "created_at": 1_699_998_000,
            })
        );
    }

    #[test]
    fn invoice_response_handles_optional_and_boundary_values() {
        let response = InvoiceResponse {
            id: u64::MAX,
            merchant: String::new(),
            payer: None,
            token: None,
            amount_usdc: 0,
            gross_usdc: u64::MAX,
            status: InvoiceStatus::Pending,
            due_date: 0,
            paid_at: None,
            created_at: None,
        };

        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["id"], u64::MAX);
        assert_eq!(value["gross_usdc"], u64::MAX);
        assert_eq!(value["amount_usdc"], 0);
        assert!(value["payer"].is_null());
        assert!(value["token"].is_null());
        assert!(value["paid_at"].is_null());
        assert!(value["created_at"].is_null());

        let round_tripped: InvoiceResponse = serde_json::from_value(value).unwrap();
        assert_eq!(round_tripped.id, u64::MAX);
        assert_eq!(round_tripped.gross_usdc, u64::MAX);
        assert!(round_tripped.payer.is_none());
        assert!(round_tripped.paid_at.is_none());

        // Optional fields may also be omitted entirely.
        let minimal = serde_json::json!({
            "id": 1,
            "merchant": "GMERCHANT",
            "amount_usdc": 500,
            "gross_usdc": 500,
            "status": "pending",
            "due_date": 100,
        });
        let parsed: InvoiceResponse = serde_json::from_value(minimal).unwrap();
        assert!(parsed.payer.is_none());
        assert!(parsed.token.is_none());
        assert!(parsed.paid_at.is_none());
        assert!(parsed.created_at.is_none());
    }

    #[test]
    fn invoice_response_rejects_missing_or_invalid_fields() {
        let missing_id = serde_json::json!({
            "merchant": "GMERCHANT",
            "amount_usdc": 500,
            "gross_usdc": 500,
            "status": "pending",
            "due_date": 100,
        });
        assert!(serde_json::from_value::<InvoiceResponse>(missing_id).is_err());

        let invalid_status = serde_json::json!({
            "id": 1,
            "merchant": "GMERCHANT",
            "amount_usdc": 500,
            "gross_usdc": 500,
            "status": "bogus",
            "due_date": 100,
        });
        assert!(serde_json::from_value::<InvoiceResponse>(invalid_status).is_err());

        let negative_amount = serde_json::json!({
            "id": 1,
            "merchant": "GMERCHANT",
            "amount_usdc": -1,
            "gross_usdc": 500,
            "status": "pending",
            "due_date": 100,
        });
        assert!(serde_json::from_value::<InvoiceResponse>(negative_amount).is_err());
    }

    fn valid_create_invoice_request() -> serde_json::Value {
        serde_json::json!({
            "merchant": "GMERCHANT",
            "token": "USDC",
            "amount_usdc": 100_500_000u64,
            "gross_usdc": 101_000_000u64,
            "expires_in_seconds": 3_600u64,
            "signed_xdr": "AAAA==",
        })
    }

    #[test]
    fn create_invoice_request_deserializes_valid_payload() {
        let request: CreateInvoiceRequest =
            serde_json::from_value(valid_create_invoice_request()).unwrap();
        assert_eq!(request.merchant, "GMERCHANT");
        assert_eq!(request.token, "USDC");
        assert_eq!(request.amount_usdc, 100_500_000);
        assert_eq!(request.gross_usdc, 101_000_000);
        assert_eq!(request.expires_in_seconds, 3_600);
        assert_eq!(request.signed_xdr, "AAAA==");
    }

    #[test]
    fn create_invoice_request_accepts_boundary_u64_values() {
        let request: CreateInvoiceRequest = serde_json::from_value(serde_json::json!({
            "merchant": "",
            "token": "",
            "amount_usdc": 0u64,
            "gross_usdc": u64::MAX,
            "expires_in_seconds": 0u64,
            "signed_xdr": "",
        }))
        .unwrap();
        assert!(request.merchant.is_empty());
        assert!(request.token.is_empty());
        assert_eq!(request.amount_usdc, 0);
        assert_eq!(request.gross_usdc, u64::MAX);
        assert_eq!(request.expires_in_seconds, 0);
        assert!(request.signed_xdr.is_empty());
    }

    #[test]
    fn create_invoice_request_rejects_missing_required_fields() {
        for field in [
            "merchant",
            "token",
            "amount_usdc",
            "gross_usdc",
            "expires_in_seconds",
            "signed_xdr",
        ] {
            let mut payload = valid_create_invoice_request();
            payload.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<CreateInvoiceRequest>(payload).is_err(),
                "missing field `{field}` should be rejected"
            );
        }
    }

    #[test]
    fn create_invoice_request_rejects_invalid_field_types() {
        let mut negative_amount = valid_create_invoice_request();
        negative_amount["amount_usdc"] = serde_json::json!(-1);
        assert!(serde_json::from_value::<CreateInvoiceRequest>(negative_amount).is_err());

        let mut decimal_gross = valid_create_invoice_request();
        decimal_gross["gross_usdc"] = serde_json::json!(100.5);
        assert!(serde_json::from_value::<CreateInvoiceRequest>(decimal_gross).is_err());

        assert!(serde_json::from_str::<CreateInvoiceRequest>(
            r#"{"merchant":"GMERCHANT","token":"USDC","amount_usdc":1,"gross_usdc":2,"expires_in_seconds":18446744073709551616,"signed_xdr":"AAAA=="}"#
        )
        .is_err());

        let mut non_string_merchant = valid_create_invoice_request();
        non_string_merchant["merchant"] = serde_json::json!(123);
        assert!(serde_json::from_value::<CreateInvoiceRequest>(non_string_merchant).is_err());

        let mut null_xdr = valid_create_invoice_request();
        null_xdr["signed_xdr"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<CreateInvoiceRequest>(null_xdr).is_err());
    }
}
