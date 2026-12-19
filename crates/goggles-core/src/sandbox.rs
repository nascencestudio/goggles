//! Running inside a Flatpak sandbox.
//!
//! When the user picks a folder the sandbox can't see, the file-chooser
//! portal hands back a stand-in path such as
//! `/run/user/1000/doc/9QykdAg074WCxF6o66ISNQ/GOG`. Games would work there,
//! but slowly (every file goes through the document portal) and the path
//! means nothing to the user. The documents portal can say what real folder
//! it stands for; if the sandbox can reach that folder directly (`~/Games`,
//! or a drive under `/run/media`, `/media` or `/mnt`), we use it instead.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// The Flatpak app id, if running in a Flatpak.
pub fn flatpak_id() -> Option<String> {
    std::env::var("FLATPAK_ID").ok().filter(|s| !s.is_empty())
}

/// Split `/run/user/<uid>/doc/<doc-id>/<rest…>` into the doc id and the rest.
fn document_path(path: &Path) -> Option<(String, PathBuf)> {
    let mut parts = path.components();
    let want = [
        Component::RootDir,
        Component::Normal("run".as_ref()),
        Component::Normal("user".as_ref()),
    ];
    for w in want {
        if parts.next()? != w {
            return None;
        }
    }
    let Component::Normal(uid) = parts.next()? else {
        return None;
    };
    if !uid.to_str()?.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if parts.next()? != Component::Normal("doc".as_ref()) {
        return None;
    }
    let Component::Normal(id) = parts.next()? else {
        return None;
    };
    let id = id.to_str()?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    // A directory export appears as <doc-id>/<dir name>; the host path the
    // portal reports already ends in that name.
    let mut rest = parts;
    rest.next()?;
    let rest: PathBuf = rest.collect();
    if rest
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some((id.to_owned(), rest))
}

async fn host_path(doc_id: &str) -> zbus::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    let conn = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.portal.Documents",
        "/org/freedesktop/portal/documents",
        "org.freedesktop.portal.Documents",
    )
    .await?;
    let mut paths: HashMap<String, Vec<u8>> = proxy.call("GetHostPaths", &(vec![doc_id],)).await?;
    Ok(paths.remove(doc_id).map(|mut bytes| {
        // Byte strings come NUL-terminated.
        if bytes.last() == Some(&0) {
            bytes.pop();
        }
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    }))
}

/// A folder the user picked, as a path Goggles should store. Outside a
/// document-portal path this is the path itself. Otherwise the real folder
/// if the sandbox can reach it, or an error saying how to allow it.
pub async fn resolve_picked_dir(picked: PathBuf) -> Result<PathBuf, String> {
    let Some((doc_id, rest)) = document_path(&picked) else {
        return Ok(picked);
    };
    let host = match host_path(&doc_id).await {
        Ok(Some(h)) if h.is_absolute() => h.join(rest),
        Ok(_) | Err(_) => {
            return Err("Goggles can't use that folder from its sandbox. Pick one in ~/Games or on another drive.".into());
        }
    };
    if host.is_dir() {
        return Ok(host);
    }
    let id = flatpak_id().unwrap_or_else(|| crate::APP_ID.to_owned());
    Err(format!(
        "Goggles can't reach {} from its sandbox. Pick a folder in ~/Games or on another drive, or allow this one with: flatpak override --user --filesystem=\"{}\" {id}",
        host.display(),
        host.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_document_paths() {
        let p = |s: &str| document_path(Path::new(s));
        assert_eq!(
            p("/run/user/1000/doc/9QykdAg074WCxF6o66ISNQ/GOG"),
            Some(("9QykdAg074WCxF6o66ISNQ".into(), PathBuf::new()))
        );
        assert_eq!(
            p("/run/user/1000/doc/abc/GOG/sub"),
            Some(("abc".into(), PathBuf::from("sub")))
        );
        assert_eq!(p("/run/media/me/SSD2/GOG"), None);
        assert_eq!(p("/run/user/1000/doc/abc"), None);
        assert_eq!(p("/run/user/x/doc/abc/GOG"), None);
        assert_eq!(p("/run/user/1000/doc/a.b/GOG"), None);
    }
}
