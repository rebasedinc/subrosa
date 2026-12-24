//! An OCI artifact tag locates a verified blob by its BLAKE3 digest. Registries address the layer by SHA-256.
use super::{http, invalid};
use crate::{
    digest::{B3, Sha256},
    format::team::{NOTE, oci_layer},
    sys::{
        net::client::{Class, Method, Net, Part, Request, Response, Url},
        rt,
    },
};
use std::{fs::File, io, path::PathBuf, sync::Arc, time::Duration};

const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const BLOB: &str = "application/octet-stream";
const EMPTY: &str = "application/vnd.oci.empty.v1+json";

pub(super) struct Registry {
    pub(super) base: String,
    origin: Url,
    net: Arc<Net>,
    config: tokio::sync::OnceCell<()>,
}

impl Registry {
    pub(super) fn new(base: &str, net: Arc<Net>) -> io::Result<Self> {
        let origin = Url::parse(base).map_err(|_| invalid())?;
        let repo = origin.path().trim_matches('/');
        if !(origin.https()
            || origin
                .host()
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()))
            || repo.is_empty()
            || repo.split('/').any(|part| {
                part.is_empty()
                    || matches!(part, "." | "..")
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
            })
        {
            return Err(invalid());
        }
        let site = origin.join("/").map_err(|_| invalid())?;
        Ok(Self {
            base: format!("{}v2/{repo}", site),
            origin,
            net,
            config: tokio::sync::OnceCell::new(),
        })
    }

    fn request(&self, method: Method, url: String, media: &str) -> io::Result<Request> {
        let to = Url::parse(&url).map_err(|_| invalid())?;
        let mut fields = vec![(
            (if method == Method::Get {
                "accept"
            } else {
                "content-type"
            })
            .to_owned(),
            media.to_owned(),
        )];
        if (to.https(), to.host(), to.port()) == (self.origin.https(), self.origin.host(), self.origin.port()) {
            match std::env::var("SUBROSA_OCI_TOKEN") {
                Ok(t) if !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()) => {
                    fields.push(("authorization".into(), format!("Bearer {t}")))
                }
                Err(std::env::VarError::NotPresent) => (),
                _ => return Err(invalid()),
            }
        } else if !to.https() {
            return Err(invalid());
        }
        Ok(Request {
            method,
            url,
            class: Class::Wait,
            fields,
            body: None,
        })
    }

    fn tag(&self, digest: B3) -> String {
        format!("{}/manifests/b3-{}", self.base, digest.hex().digits(64))
    }

    async fn layer(&self, expected: (B3, u64)) -> io::Result<Option<Sha256>> {
        let mut response = self
            .net
            .fetch(self.request(Method::Get, self.tag(expected.0), MANIFEST)?);
        if !http::found(&mut response).await? {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        while let Some(part) = response.next().await.map_err(http::net_error)? {
            let Part::Body(part) = part else { return Err(invalid()) };
            if part.len() > NOTE - bytes.len() {
                return Err(invalid());
            }
            bytes.extend(part);
        }
        oci_layer(&bytes, expected.1).map(Some).ok_or_else(invalid)
    }

    pub(super) async fn download(
        &self,
        rt: &rt::Context,
        path: Option<PathBuf>,
        expected: (B3, u64),
    ) -> io::Result<Option<Duration>> {
        let Some(sha) = self.layer(expected).await? else {
            return Ok(None);
        };
        let mut response = self
            .net
            .fetch(self.request(Method::Get, format!("{}/blobs/{sha}", self.base), BLOB)?);
        if !http::found(&mut response).await? {
            return Ok(None);
        }
        http::receive(rt, response, path, expected).await
    }

    async fn upload(&self, rt: &rt::Context, body: Option<(File, usize)>, sha: Sha256) -> io::Result<()> {
        let base = format!("{}/blobs/uploads/", self.base);
        let mut start = self.request(Method::Post, base.clone(), BLOB)?;
        start.body = Some(Vec::new().into());
        let fields = head(&mut self.net.fetch(start), 202).await?;
        let location = std::str::from_utf8(fields.get(b"location").ok_or_else(invalid)?).map_err(|_| invalid())?;
        let url = Url::parse(&base)
            .and_then(|url| url.join(location))
            .map_err(|_| invalid())?
            .to_string();
        let separator = if url.contains('?') { '&' } else { '?' };
        let mut commit = self.request(Method::Put, format!("{url}{separator}digest={sha}"), BLOB)?;
        if let Some(body) = body {
            commit.body = Some(Vec::new().into());
            let (mut response, reader) = self.net.upload(commit, rt, body);
            match rt::until(head(&mut response, 201), reader).await {
                Err(reply) => reply.map(|_| ()),
                Ok(error) => Err(error),
            }
        } else {
            commit.body = Some(b"{}".to_vec().into());
            head(&mut self.net.fetch(commit), 201).await.map(|_| ())
        }
    }

    pub(super) async fn put(&self, rt: &rt::Context, file: PathBuf, expected: (B3, u64)) -> io::Result<bool> {
        http::bounded(http::TRANSFER, async {
            let (file, sha) = http::upload_file(rt, file, expected.1, expected.0, true).await?;
            if self.layer(expected).await?.is_some() {
                return Ok(false);
            }
            let empty = Sha256::of(b"{}");
            self.config.get_or_try_init(|| self.upload(rt, None, empty)).await?;
            let length = usize::try_from(expected.1).map_err(io::Error::other)?;
            self.upload(rt, Some((file, length)), sha).await?;
            let document = format!(
                r#"{{"schemaVersion":2,"mediaType":"{MANIFEST}","artifactType":"application/vnd.subrosa.blob.v1","config":{{"mediaType":"{EMPTY}","digest":"{empty}","size":2}},"layers":[{{"mediaType":"{BLOB}","digest":"{sha}","size":{length}}}]}}"#
            );
            let mut request = self.request(Method::Put, self.tag(expected.0), MANIFEST)?;
            request.body = Some(document.into_bytes().into());
            head(&mut self.net.fetch(request), 201).await?;
            Ok(true)
        })
        .await
    }
}

async fn head(response: &mut Response, expected: u16) -> io::Result<crate::sys::net::Fields> {
    match response.next().await.map_err(http::net_error)? {
        Some(Part::Head { status, fields }) if status == expected => Ok(fields),
        Some(Part::Head { status, .. }) => Err(http::status_error(status)),
        _ => Err(invalid()),
    }
}
