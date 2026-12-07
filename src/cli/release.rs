//! `sr self update` and `sr self rollback`: the release of this host in place of the running `sr`, and the swap of
//! `sr` and `sr-previous` (`ops::release`).

use super::{EXIT_FAILED, Failed, Format, args::Parsed, query::inputs, records};
use crate::{ops::release, sys::rt};

/// `sr self update`. Human output names the version and the revision of the release, its archive, the place of `sr`,
/// and that of the replaced version.
pub(super) async fn update(runtime: &rt::Context, parsed: &Parsed, format: Format) -> Result<String, Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let updated = release::update(runtime, &request, parsed.args.first().map(String::as_str))
        .await
        .map_err(|errors| (errors, EXIT_FAILED))?;
    Ok(match format {
        Format::Json => records::updated(&updated),
        Format::Human => match &updated.previous {
            Some(previous) => format!(
                "Updated `{}` to version {} at revision {}, from `{}` ({})\nThe previous version is `{}`. `sr self \
                 rollback` restores it.\n",
                updated.path.display(),
                updated.version,
                updated.revision,
                updated.source,
                updated.digest,
                previous.display()
            ),
            None => format!(
                "`{}` is version {} at revision {}, the release of `{}` ({}), so nothing changed\n",
                updated.path.display(),
                updated.version,
                updated.revision,
                updated.source,
                updated.digest
            ),
        },
    })
}

/// `sr self rollback`.
pub(super) fn rollback(format: Format) -> Result<String, Failed> {
    let installed = release::rollback().map_err(|errors| (errors, EXIT_FAILED))?;
    Ok(match format {
        Format::Json => records::rolled(&installed),
        Format::Human => format!(
            "Restored the previous version as `{}`\nThe replaced version is `{}`. `sr self rollback` restores it.\n",
            installed.path.display(),
            installed.previous.display()
        ),
    })
}
