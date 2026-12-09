//! Bounded S3 transfers, authenticated with AWS Signature Version 4 when credentials are present.

use crate::format::team::{BYTES, NOTE, invalid};
use crate::{
    digest::{self, B3, B3Stream, Sha256, Sha256Stream},
    format::toml::Datetime,
    sys::{
        net::client::{Class, Method, Net, Part, Request, Response, Url},
        rt,
    },
};
use std::{
    fs::File,
    io::{self, Write as _},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const WAIT: Duration = Duration::from_secs(5);
pub(super) const TRANSFER: Duration = Duration::from_secs(30);

pub(crate) struct S3 {
    pub(super) base: String,
    region: String,
    net: Arc<Net>,
}

impl S3 {
    pub(super) fn new(base: &str, net: Arc<Net>) -> io::Result<Self> {
        let url = Url::parse(base).map_err(|_| invalid())?;
        let local = url.host().parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if !(url.https() || local)
            || !url
                .path()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/_.-~".contains(&b))
            || url.path().split('/').any(|part| matches!(part, "." | ".."))
        {
            return Err(io::Error::other(
                "the team store needs an HTTPS bucket URL or a loopback fixture",
            ));
        }
        let region = std::env::var("AWS_REGION")
            .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
            .unwrap_or_else(|_| "us-east-1".into());
        if region.is_empty() || !region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(invalid());
        }
        Ok(Self {
            base: url.to_string().trim_end_matches('/').to_owned(),
            region,
            net,
        })
    }

    fn request(&self, method: Method, object: &str, hash: Sha256) -> io::Result<Request> {
        let url = format!("{}/{object}", self.base);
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
                let scope = format!("{day}/{}/s3/aws4_request", self.region);
                let message = format!(
                    "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
                    Sha256::of(canonical.as_bytes()).hex().digits(64)
                );
                let mac = |key: &[u8], data: &str| rscrypto::HmacSha256::mac(key, data.as_bytes()).to_bytes();
                let date = mac(format!("AWS4{secret}").as_bytes(), &day);
                let region = mac(&date, &self.region);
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
        Ok(Request {
            method,
            url,
            fields,
            class: Class::Wait,
            body: None,
        })
    }

    pub(super) async fn note(&self, path: &str) -> io::Result<Option<String>> {
        bounded(WAIT, async {
            let mut response = self.net.fetch(self.request(Method::Get, path, Sha256::of(&[]))?);
            if !found(&mut response).await? {
                return Ok(None);
            }
            let mut bytes = Vec::new();
            while let Some(part) = response.next().await.map_err(net_error)? {
                let Part::Body(part) = part else {
                    return Err(invalid());
                };
                if part.len() > NOTE - bytes.len() {
                    return Err(invalid());
                }
                bytes.extend_from_slice(&part);
            }
            String::from_utf8(bytes).map(Some).map_err(|_| invalid())
        })
        .await
    }

    /// Verifies one blob while streaming. A signer can check an existing object without retaining another copy.
    pub(super) async fn download(
        &self,
        runtime: &rt::Context,
        object: &str,
        path: Option<PathBuf>,
        expected: (B3, u64),
    ) -> io::Result<Option<Duration>> {
        let mut response = self.net.fetch(self.request(Method::Get, object, Sha256::of(&[]))?);
        if !found(&mut response).await? {
            return Ok(None);
        }
        let mut file = runtime
            .blocking(0, move || path.map(File::create_new).transpose())
            .await?;
        let (mut left, mut hash, mut verified) = (expected.1, B3Stream::default(), Duration::ZERO);
        while let Some(part) = response.next().await.map_err(net_error)? {
            let Part::Body(bytes) = part else {
                return Err(invalid());
            };
            left = left.checked_sub(bytes.len() as u64).ok_or_else(invalid)?;
            (file, hash, verified) = runtime
                .blocking(bytes.len(), move || -> io::Result<_> {
                    if let Some(target) = &mut file {
                        target.write_all(&bytes)?;
                    }
                    let start = Instant::now();
                    hash.update(&bytes);
                    Ok((file, hash, verified + start.elapsed()))
                })
                .await?;
        }
        let start = Instant::now();
        if left != 0 || hash.digest() != expected.0 {
            return Err(invalid());
        }
        Ok(Some(verified + start.elapsed()))
    }

    pub(super) async fn put_note(&self, object: &str, note: String) -> io::Result<bool> {
        let mut request = self.request(Method::Put, object, Sha256::of(note.as_bytes()))?;
        request.body = Some(note.into_bytes().into());
        bounded(WAIT, created(&mut self.net.fetch(request))).await
    }

    pub(super) async fn put(
        &self,
        runtime: &rt::Context,
        object: &str,
        file: PathBuf,
        length: u64,
        expected: B3,
    ) -> io::Result<bool> {
        if length > BYTES {
            return Err(invalid());
        }
        let (file, sha) = runtime
            .blocking(0, move || {
                use std::io::{Read as _, Seek as _};
                let mut file = super::regular(&file)?;
                if file.metadata()?.len() != length {
                    return Err(invalid());
                }
                let (mut sha, mut content) = (Sha256Stream::default(), B3Stream::default());
                let mut read = 0_u64;
                digest::absorb(&mut (&mut file).take(length + 1), |part| {
                    sha.update(part);
                    content.update(part);
                    read += part.len() as u64;
                    Ok(())
                })?;
                if read != length || expected != content.digest() {
                    return Err(invalid());
                }
                file.rewind()?;
                Ok((file, sha.digest()))
            })
            .await?;
        let mut request = self.request(Method::Put, object, sha)?;
        request.body = Some(Vec::new().into());
        let (mut reply, reader) = self.net.upload(
            request,
            runtime,
            (file, usize::try_from(length).map_err(io::Error::other)?),
        );
        bounded(TRANSFER, async {
            match rt::until(created(&mut reply), reader).await {
                Err(reply) => reply,
                Ok(error) => Err(error),
            }
        })
        .await
    }
}

pub(super) async fn bounded<T>(duration: Duration, task: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    rt::until(rt::sleep(duration), task)
        .await
        .unwrap_or_else(|()| Err(io::Error::new(io::ErrorKind::TimedOut, "team store deadline expired")))
}

async fn found(response: &mut Response) -> io::Result<bool> {
    match response.next().await.map_err(net_error)? {
        Some(Part::Head { status: 200, .. }) => Ok(true),
        Some(Part::Head { status: 404, .. }) => Ok(false),
        Some(Part::Head { status, .. }) => Err(status_error(status)),
        _ => Err(invalid()),
    }
}

async fn created(response: &mut Response) -> io::Result<bool> {
    match response.next().await.map_err(net_error)? {
        Some(Part::Head { status: 200..=204, .. }) => Ok(true),
        Some(Part::Head { status: 412, .. }) => Ok(false),
        Some(Part::Head { status, .. }) => Err(status_error(status)),
        _ => Err(invalid()),
    }
}

fn status_error(status: u16) -> io::Error {
    io::Error::other(format!("team store returned HTTP {status}"))
}
fn net_error(error: crate::sys::net::client::Error) -> io::Error {
    io::Error::other(format!("team store connection failed ({error:?})"))
}
