//! AWS Signature Version 4 for a team store.

use crate::{
    digest::{self, Sha256},
    format::{team::invalid, toml::Datetime},
    sys::net::client::Method,
};
use std::{
    io,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn region() -> io::Result<String> {
    let region = std::env::var("AWS_REGION")
        .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
        .unwrap_or_else(|_| "us-east-1".into());
    if region.is_empty() || !region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(invalid());
    }
    Ok(region)
}

pub(super) fn fields(method: Method, url: &str, hash: Sha256, region: &str) -> io::Result<Vec<(String, String)>> {
    let mut fields = Vec::new();
    if method == Method::Put {
        fields.push(("if-none-match".into(), "*".into()));
    }
    match (
        std::env::var("AWS_ACCESS_KEY_ID"),
        std::env::var("AWS_SECRET_ACCESS_KEY"),
    ) {
        (Err(std::env::VarError::NotPresent), Err(std::env::VarError::NotPresent)) if method == Method::Get => (),
        (Ok(id), Ok(secret)) if !id.is_empty() && !secret.is_empty() => {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_secs();
            let time = Datetime::utc(i64::try_from(time).map_err(io::Error::other)?);
            let (d, t) = (time.date.ok_or_else(invalid)?, time.time.ok_or_else(invalid)?);
            let day = format!("{:04}{:02}{:02}", d.year, d.month, d.day);
            let stamp = format!("{day}T{:02}{:02}{:02}Z", t.hour, t.minute, t.second);
            let (host, path) = url
                .split_once("://")
                .and_then(|(_, rest)| rest.split_once('/'))
                .ok_or_else(invalid)?;
            let payload = hash.hex();
            fields.extend([
                ("x-amz-content-sha256".into(), payload.digits(64).into()),
                ("x-amz-date".into(), stamp.clone()),
            ]);
            if let Ok(token) = std::env::var("AWS_SESSION_TOKEN") {
                fields.push(("x-amz-security-token".into(), token));
            }
            let mut signed: Vec<(&str, &str)> = fields
                .iter()
                .map(|(k, v): &(String, String)| (k.as_str(), v.as_str()))
                .collect();
            signed.push(("host", host));
            signed.sort_unstable();
            if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || signed
                    .iter()
                    .any(|(_, v)| v.bytes().any(|b| b.is_ascii_control() || b == b' '))
            {
                return Err(invalid());
            }
            let names = signed.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");
            let headers: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
            let verb = if method == Method::Put { "PUT" } else { "GET" };
            let canonical = format!("{verb}\n/{path}\n\n{headers}\n{names}\n{}", payload.digits(64));
            let scope = format!("{day}/{region}/s3/aws4_request");
            let message = format!(
                "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
                Sha256::of(canonical.as_bytes()).hex().digits(64)
            );
            let mac = |key: &[u8], data: &str| rscrypto::HmacSha256::mac(key, data.as_bytes()).to_bytes();
            let date = mac(format!("AWS4{secret}").as_bytes(), &day);
            let region = mac(&date, region);
            let key = mac(&mac(&region, "s3"), "aws4_request");
            let sig = digest::Hex::of(&mac(&key, &message));
            fields.push((
                "authorization".into(),
                format!(
                    "AWS4-HMAC-SHA256 Credential={id}/{scope}, SignedHeaders={names}, Signature={}",
                    sig.digits(64)
                ),
            ));
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "S3 credentials are incomplete",
            ));
        }
    }
    Ok(fields)
}
