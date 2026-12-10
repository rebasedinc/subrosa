//! Bounded transfers for HTTP object stores.

use crate::format::team::{BYTES, NOTE, invalid};
use crate::{
    digest::{self, B3, B3Stream, Sha256, Sha256Stream},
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
    time::{Duration, Instant},
};

pub(super) const WAIT: Duration = Duration::from_secs(5);
pub(super) const TRANSFER: Duration = Duration::from_secs(30);

pub(crate) struct Http {
    pub(super) base: String,
    service: Service,
    net: Arc<Net>,
}

enum Service {
    S3(String),
    Azure,
    Google,
}

impl Http {
    pub(super) fn new(base: &str, net: Arc<Net>) -> io::Result<Self> {
        let (service, base) = if let Some(url) = base.strip_prefix("azure+") {
            (Service::Azure, url)
        } else if let Some(url) = base.strip_prefix("gcs+") {
            (Service::Google, url)
        } else {
            (Service::S3(super::s3::region()?), base)
        };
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
        Ok(Self {
            base: url.to_string().trim_end_matches('/').to_owned(),
            service,
            net,
        })
    }

    fn request(&self, method: Method, object: &str, hash: Sha256) -> io::Result<Request> {
        let url = format!("{}/{object}", self.base);
        let fields = match &self.service {
            Service::S3(region) => super::s3::fields(method, &url, hash, region)?,
            service => {
                let mut fields = Vec::new();
                match service {
                    Service::Azure => {
                        fields.push(("x-ms-date".into(), azure_date()?));
                        fields.push(("x-ms-version".into(), "2023-11-03".into()));
                        if method == Method::Put {
                            fields.push(("x-ms-blob-type".into(), "BlockBlob".into()));
                            fields.push(("if-none-match".into(), "*".into()));
                        }
                    }
                    Service::Google if method == Method::Put => {
                        fields.push(("x-goog-if-generation-match".into(), "0".into()));
                    }
                    _ => (),
                }
                let key = if matches!(service, Service::Azure) {
                    "SUBROSA_AZURE_TOKEN"
                } else {
                    "SUBROSA_GCS_TOKEN"
                };
                match std::env::var(key) {
                    Ok(token) if !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()) => {
                        fields.push(("authorization".into(), format!("Bearer {token}")));
                    }
                    Err(std::env::VarError::NotPresent) if method == Method::Get => (),
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "the team store needs a bearer token",
                        ));
                    }
                }
                fields
            }
        };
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
        receive(runtime, response, path, expected).await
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
        let (file, sha) = upload_file(runtime, file, length, expected, matches!(self.service, Service::S3(_))).await?;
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

pub(super) async fn upload_file(
    runtime: &rt::Context,
    file: PathBuf,
    length: u64,
    expected: B3,
    signing: bool,
) -> io::Result<(File, Sha256)> {
    if length > BYTES {
        return Err(invalid());
    }
    runtime
        .blocking(0, move || {
            use std::io::{Read as _, Seek as _};
            let mut file = super::regular(&file)?;
            if file.metadata()?.len() != length {
                return Err(invalid());
            }
            let (mut sha, mut content) = (signing.then(Sha256Stream::default), B3Stream::default());
            let mut read = 0_u64;
            digest::absorb(&mut (&mut file).take(length + 1), |part| {
                if let Some(sha) = &mut sha {
                    sha.update(part);
                }
                content.update(part);
                read += part.len() as u64;
                Ok(())
            })?;
            if read != length || expected != content.digest() {
                return Err(invalid());
            }
            file.rewind()?;
            Ok((file, sha.map_or_else(|| Sha256::of(&[]), |sha| sha.digest())))
        })
        .await
}

pub(super) async fn receive(
    runtime: &rt::Context,
    mut response: Response,
    path: Option<PathBuf>,
    expected: (B3, u64),
) -> io::Result<Option<Duration>> {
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

fn azure_date() -> io::Result<String> {
    let utc = crate::format::toml::Datetime::utc(crate::resolve::instant());
    let (date, time) = (utc.date.ok_or_else(invalid)?, utc.time.ok_or_else(invalid)?);
    let weekdays = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let weekday = weekdays[usize::try_from(date.unix_days().rem_euclid(7)).map_err(io::Error::other)?];
    let month = months[usize::from(date.month) - 1];
    Ok(format!(
        "{weekday}, {:02} {month} {:04} {:02}:{:02}:{:02} GMT",
        date.day, date.year, time.hour, time.minute, time.second
    ))
}

pub(super) async fn bounded<T>(duration: Duration, task: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    rt::until(rt::sleep(duration), task)
        .await
        .unwrap_or_else(|()| Err(io::Error::new(io::ErrorKind::TimedOut, "team store deadline expired")))
}

pub(super) async fn found(response: &mut Response) -> io::Result<bool> {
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
        Some(Part::Head {
            status: 409, fields, ..
        }) if fields.get(b"x-ms-error-code") == Some(b"BlobAlreadyExists") => Ok(false),
        Some(Part::Head { status, .. }) => Err(status_error(status)),
        _ => Err(invalid()),
    }
}

pub(super) fn status_error(status: u16) -> io::Error {
    io::Error::other(format!("team store returned HTTP {status}"))
}
pub(super) fn net_error(error: crate::sys::net::client::Error) -> io::Error {
    io::Error::other(format!("team store connection failed ({error:?})"))
}
