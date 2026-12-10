//! An object store creates a name once. A conflicting publication verifies the bytes already at that name.
use super::{http, invalid, regular};
use crate::{
    digest::{self, B3, B3Stream},
    format::team::{BYTES, NOTE},
    sys::{net::client::Net, rt},
};
use std::{
    fs::{self, File},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) enum Objects {
    Http(http::Http),
    Directory(String),
    Oci(super::oci::Registry),
}

impl Objects {
    pub(super) fn new(endpoint: &str, net: Arc<Net>) -> io::Result<Self> {
        if let Some(base) = endpoint.strip_prefix("oci+") {
            return super::oci::Registry::new(base, net).map(Self::Oci);
        }
        if let Some(dir) = endpoint.strip_prefix("dir:") {
            if !Path::new(dir).is_absolute() {
                return Err(io::Error::other("a shared directory needs an absolute path"));
            }
            return Ok(Self::Directory(dir.to_owned()));
        }
        http::Http::new(endpoint, net).map(Self::Http)
    }

    pub(super) fn record_error() -> io::Error {
        io::Error::other("use an atomic record store in SUBROSA_REMOTE and the blob endpoint in SUBROSA_REMOTE_BLOBS")
    }

    pub(super) fn endpoint(&self) -> &str {
        match self {
            Self::Http(http) => &http.base,
            Self::Oci(registry) => &registry.base,
            Self::Directory(dir) => dir,
        }
    }

    pub(super) async fn note(&self, rt: &rt::Context, object: &str) -> io::Result<Option<String>> {
        match self {
            Self::Http(http) => http.note(object).await,
            Self::Oci(_) => Err(Self::record_error()),
            Self::Directory(dir) => {
                let path = local(dir, object);
                http::bounded(http::WAIT, rt.blocking(NOTE, move || missing(super::read_note(&path)))).await
            }
        }
    }

    pub(super) async fn put_note(&self, rt: &rt::Context, object: &str, note: String) -> io::Result<bool> {
        match self {
            Self::Http(http) => http.put_note(object, note).await,
            Self::Oci(_) => Err(Self::record_error()),
            Self::Directory(dir) => {
                let path = local(dir, object);
                http::bounded(
                    http::WAIT,
                    rt.blocking(NOTE, move || create(&path, |f| f.write_all(note.as_bytes()))),
                )
                .await
            }
        }
    }

    pub(super) async fn download(
        &self,
        rt: &rt::Context,
        object: &str,
        target: Option<PathBuf>,
        expected: (B3, u64),
    ) -> io::Result<Option<Duration>> {
        match self {
            Self::Http(http) => http.download(rt, object, target, expected).await,
            Self::Oci(registry) => registry.download(rt, target, expected).await,
            Self::Directory(dir) => {
                let path = local(dir, object);
                http::bounded(
                    http::TRANSFER,
                    rt.blocking(NOTE, move || {
                        let Some(source) = missing(regular(&path))? else {
                            return Ok(None);
                        };
                        let mut target = target.map(File::create_new).transpose()?;
                        copy(source, target.as_mut(), expected).map(Some)
                    }),
                )
                .await
            }
        }
    }

    pub(super) async fn put(
        &self,
        rt: &rt::Context,
        object: &str,
        source: PathBuf,
        len: u64,
        digest: B3,
    ) -> io::Result<bool> {
        match self {
            Self::Http(http) => http.put(rt, object, source, len, digest).await,
            Self::Oci(registry) => registry.put(rt, source, (digest, len)).await,
            Self::Directory(dir) => {
                let path = local(dir, object);
                http::bounded(
                    http::TRANSFER,
                    rt.blocking(NOTE, move || {
                        create(&path, |out| {
                            copy(regular(&source)?, Some(out), (digest, len)).map(|_| ())
                        })
                    }),
                )
                .await
            }
        }
    }
}

// Each generated name is one component. The directory has no storage-controlled intermediate paths.
fn local(dir: &str, object: &str) -> PathBuf {
    Path::new(dir).join(object.replace('/', "."))
}

fn missing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

fn create(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<bool> {
    let dir = path.parent().ok_or_else(invalid)?;
    fs::create_dir_all(dir)?;
    let temp = crate::sys::fs::unique(&dir.join("pending"));
    let mut output = File::create_new(&temp)?;
    let written = write(&mut output).and_then(|()| output.sync_all());
    drop(output);
    if let Err(error) = written {
        fs::remove_file(&temp)?;
        return Err(error);
    }
    match crate::store::publish_file(&temp, path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

fn copy(source: File, mut target: Option<&mut File>, (digest, len): (B3, u64)) -> io::Result<Duration> {
    if len > BYTES || source.metadata()?.len() != len {
        return Err(invalid());
    }
    let mut left = len;
    let mut hash = B3Stream::default();
    let mut verify = Duration::ZERO;
    digest::absorb(&mut source.take(len + 1), |part| {
        left = left.checked_sub(part.len() as u64).ok_or_else(invalid)?;
        let start = Instant::now();
        hash.update(part);
        verify += start.elapsed();
        if let Some(out) = &mut target {
            out.write_all(part)?;
        }
        Ok(())
    })?;
    if left != 0 || hash.digest() != digest {
        return Err(invalid());
    }
    Ok(verify)
}
