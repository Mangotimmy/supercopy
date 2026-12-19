//! Temporary materialization of remote files for an existing duplex session.
use crate::core::{
    relay,
    remote::{mask_url_password, RemoteEndpoint},
};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) struct RemoteSources {
    root: PathBuf,
}

impl RemoteSources {
    pub(super) fn new() -> Result<Self, String> {
        let mut nonce = [0u8; 16];
        crate::core::remote::ssh::cng::random_bytes(&mut nonce)?;
        let root = std::env::temp_dir().join(format!(
            "SuperCopy-peer-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        fs::create_dir(&root)
            .map_err(|error| format!("Could not create remote staging directory: {error}"))?;
        Ok(Self { root })
    }

    pub(super) fn download(
        &self,
        endpoint: &RemoteEndpoint,
        index: usize,
        is_directory: bool,
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        let remote_path = relay::remote_endpoint_path(endpoint).trim_end_matches('/');
        let name = relay::remote_file_name(remote_path);
        let relative = safe_leaf(&name)?;
        // Each source has its own staging directory so identical names are never overwritten.
        let parent = self.root.join(index.to_string());
        fs::create_dir(&parent).map_err(|error| error.to_string())?;
        let output = parent.join(relative);
        if !is_directory {
            download_file(endpoint, &output, cancel)?;
            return Ok(output);
        }

        fs::create_dir(&output).map_err(|error| error.to_string())?;
        let remote_path = if remote_path.is_empty() {
            "/"
        } else {
            remote_path
        };
        let mut pending = vec![(remote_path.to_owned(), output.clone(), 0)];
        let mut total_entries = 0;
        while let Some((directory, staged, depth)) = pending.pop() {
            if cancel.load(Ordering::Acquire) {
                return Err("Remote staging cancelled".into());
            }
            let remote = relay::remote_endpoint_with_path(endpoint, &directory);
            let entries =
                relay::list_remote_directory(&remote).map_err(|error| mask_url_password(&error))?;
            let mut names = HashSet::new();
            for entry in entries {
                if entry.name == "." || entry.name == ".." {
                    continue;
                }
                if cancel.load(Ordering::Acquire) {
                    return Err("Remote staging cancelled".into());
                }
                total_entries += 1;
                if total_entries > 100_000 || depth >= 64 {
                    return Err("Remote directory exceeds the staging limit".into());
                }
                let path = staged.join(safe_leaf(&entry.name)?);
                if !names.insert(entry.name.to_uppercase()) {
                    return Err("Two remote entries resolve to the same Windows file name".into());
                }
                let child = format!("{}/{}", directory.trim_end_matches('/'), entry.name);
                if entry.is_directory {
                    fs::create_dir(&path).map_err(|error| error.to_string())?;
                    pending.push((child, path, depth + 1));
                } else {
                    download_file(
                        &relay::remote_endpoint_with_path(endpoint, &child),
                        &path,
                        cancel,
                    )?;
                }
            }
        }
        Ok(output)
    }
}

fn safe_leaf(name: &str) -> Result<PathBuf, String> {
    let relative = super::protocol::sanitize_relative_path(name)?;
    if relative.components().count() != 1 || name.contains(['/', '\\']) {
        return Err("Invalid remote file name".into());
    }
    Ok(relative)
}

fn download_file(
    endpoint: &RemoteEndpoint,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let path = output.to_str().ok_or("Invalid staging path")?;
    relay::download_remote_to(endpoint, path, cancel, None)
        .map_err(|error| mask_url_password(&error))?;
    Ok(())
}

impl Drop for RemoteSources {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
