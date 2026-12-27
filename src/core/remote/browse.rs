//! UI-free remote directory enumeration shared by the file browser page and the site manager.

use crate::core::browser::{format_unix_local, BrowserEntry};
use crate::core::remote::credentials::{decrypt_password, FtpSite};
use crate::core::remote::nfs::client::DEFAULT_NFS_PORT;
use crate::core::remote::ssh::sftp::sftp_options_from;
use crate::core::remote::ssh::HostKeyPrompter;
use crate::core::remote::{mask_url_password, FtpClient, NfsClient, RemoteEndpoint, SftpClient};

/// Returns the translated reason key if this site's protocol requires Pro and `is_pro` is false.
pub fn pro_required_reason(site: &FtpSite, is_pro: bool) -> Option<&'static str> {
    if is_pro {
        return None;
    }
    match site.protocol.to_ascii_lowercase().as_str() {
        "sftp" | "webdav" | "webdavs" => Some("ftp.status.pro_required"),
        _ => None,
    }
}

pub fn normalize_remote_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    let replaced = trimmed.replace('\\', "/");
    // Collapse consecutive slashes so `//host/home` or `/home//sub` becomes clean `/...`.
    let mut s = String::with_capacity(replaced.len() + 1);
    s.push('/');
    let mut prev_slash = true;
    for ch in replaced.chars() {
        if ch == '/' {
            if !prev_slash {
                s.push('/');
                prev_slash = true;
            }
        } else {
            s.push(ch);
            prev_slash = false;
        }
    }
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

/// Normalizes a remote path and strips an accidental leading `/<host>` prefix
/// (which can happen when a UNC-style `\\host\share\dir` path is stored in an FTP/SFTP site).
pub fn normalize_remote_path_for_host(path: &str, host: &str) -> String {
    let norm = normalize_remote_path(path);
    let h = host.trim();
    if !h.is_empty() {
        let prefix = format!("/{}", h);
        if norm.eq_ignore_ascii_case(&prefix) {
            return "/".to_string();
        }
        let prefix_slash = format!("/{}/", h);
        if norm.len() > prefix_slash.len()
            && norm
                .get(..prefix_slash.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(&prefix_slash))
        {
            return normalize_remote_path(&norm[prefix.len()..]);
        }
    }
    norm
}

pub fn parent_remote_path(path: &str) -> Option<String> {
    let norm = normalize_remote_path(path);
    if norm == "/" {
        return None;
    }
    match norm.rfind('/') {
        Some(0) | None => Some("/".to_string()),
        Some(idx) => Some(norm[..idx].to_string()),
    }
}

pub fn join_remote_path(base: &str, child: &str) -> String {
    let norm = normalize_remote_path(base);
    let c = child.trim_matches('/');
    if c.is_empty() {
        norm
    } else if norm == "/" {
        format!("/{}", c)
    } else {
        format!("{}/{}", norm, c)
    }
}

fn format_site_url(site: &FtpSite, path: &str, mask_password: bool) -> String {
    let proto = site.protocol.to_ascii_lowercase();
    if proto == "unc" {
        return path.to_string();
    }
    let norm = normalize_remote_path(path);
    let scheme = match proto.as_str() {
        "ftps_explicit" | "ftps_implicit" => "ftps",
        "webdavs" => "webdavs",
        "webdav" => "webdav",
        "sftp" => "sftp",
        "nfs" => "nfs",
        _ => if site.use_ssl { "ftps" } else { "ftp" },
    };
    let effective_port = if site.port == 0 {
        match proto.as_str() {
            "ftps_implicit" => 990,
            "sftp" => 22,
            "webdav" => 80,
            "webdavs" => 443,
            "nfs" => DEFAULT_NFS_PORT,
            _ => 21,
        }
    } else {
        site.port
    };
    let scheme_default_port: u16 = match scheme {
        "ftps" => 990,
        "sftp" => 22,
        "webdav" => 80,
        "webdavs" => 443,
        "nfs" => DEFAULT_NFS_PORT,
        _ => 21,
    };
    let port_part = if effective_port == scheme_default_port {
        String::new()
    } else {
        format!(":{}", effective_port)
    };
    let user_part = if !site.user.is_empty() && proto != "nfs" {
        let u = crate::core::remote::percent_encode_userinfo(&site.user);
        let pass = decrypt_password(&site.encrypted_password).unwrap_or_default();
        if !pass.is_empty() {
            if mask_password {
                format!("{}:***@", u)
            } else {
                crate::core::remote::remember_session_password(
                    &site.host,
                    effective_port,
                    &site.user,
                    &pass,
                );
                format!("{}@", u)
            }
        } else {
            format!("{}@", u)
        }
    } else {
        String::new()
    };
    format!("{}://{}{}{}{}", scheme, user_part, site.host, port_part, norm)
}

pub fn build_site_url(site: &FtpSite, path: &str) -> String {
    format_site_url(site, path, true)
}

/// Builds the transfer URL (without embedding the secret password; caches it in the session
/// password store so `RemoteEndpoint::parse` resolves it at transfer time).
pub fn build_transfer_url(site: &FtpSite, path: &str) -> String {
    format_site_url(site, path, false)
}

fn sort_and_cap(mut entries: Vec<BrowserEntry>, limit: usize) -> (Vec<BrowserEntry>, bool) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let cap = limit.max(1);
    if entries.len() > cap {
        entries.truncate(cap);
        (entries, true)
    } else {
        (entries, false)
    }
}

/// Connects to `site` and lists `path`, using the 15-second TTL `RemoteBrowserCache` unless
/// `force_refresh` is `true`. Returns `(resolved_path, entries, truncated)`.
pub fn list_remote_cached(
    site: &FtpSite,
    path: &str,
    limit: usize,
    prompter: Option<Box<dyn HostKeyPrompter>>,
    force_refresh: bool,
) -> Result<(String, Vec<BrowserEntry>, bool), String> {
    let site_key = format!(
        "{}:{}:{}:{}",
        site.protocol.to_ascii_lowercase(),
        site.host.trim().to_ascii_lowercase(),
        site.port,
        site.user.trim().to_ascii_lowercase()
    );
    let cache = crate::core::remote::browser_pool::global_remote_browser_cache();
    if force_refresh {
        cache.invalidate_path(&site_key, path);
    } else if let Some(hit) = cache.get(&site_key, path) {
        return Ok((hit.path, hit.entries, hit.truncated));
    }
    let res = list_remote_with_resolved_path(site, path, limit, prompter)?;
    cache.insert(
        &site_key,
        path,
        crate::core::remote::browser_pool::CachedDirListing {
            path: res.0.clone(),
            entries: res.1.clone(),
            truncated: res.2,
        },
    );
    Ok(res)
}

/// Connects to `site` and lists `path`, returning `(entries, truncated)` with all errors password-masked.
pub fn list_remote(
    site: &FtpSite,
    path: &str,
    limit: usize,
    prompter: Option<Box<dyn HostKeyPrompter>>,
) -> Result<(Vec<BrowserEntry>, bool), String> {
    list_remote_with_resolved_path(site, path, limit, prompter)
        .map(|(_, entries, truncated)| (entries, truncated))
}

/// Connects to `site` and lists `path`, returning `(resolved_path, entries, truncated)`.
/// For FTP/FTPS servers that reject `CWD` on a non-existent default path (e.g. chrooted `/`),
/// `resolved_path` reflects the server's actual `PWD` so the UI breadcrumbs stay in sync.
pub fn list_remote_with_resolved_path(
    site: &FtpSite,
    path: &str,
    limit: usize,
    prompter: Option<Box<dyn HostKeyPrompter>>,
) -> Result<(String, Vec<BrowserEntry>, bool), String> {
    let proto = site.protocol.to_ascii_lowercase();
    if proto == "unc" {
        let local_path = if path.is_empty() {
            site.remote_path.trim()
        } else {
            path.trim()
        };
        if local_path.starts_with("\\\\") {
            let pass = decrypt_password(&site.encrypted_password).unwrap_or_default();
            let mode = if site.user.trim().is_empty() {
                crate::platform::smb_discovery::SmbAuthMode::WindowsIntegrated
            } else {
                crate::platform::smb_discovery::SmbAuthMode::Custom {
                    username: site.user.trim(),
                    password: &pass,
                }
            };
            crate::platform::smb_discovery::authenticate_and_verify_smb_share(
                local_path, mode, false,
            )?;
        }
        return crate::core::browser::list_local_dir(local_path, limit)
            .map(|(entries, truncated)| (local_path.to_string(), entries, truncated));
    }

    let search_path = normalize_remote_path_for_host(
        if path.is_empty() {
            &site.remote_path
        } else {
            path
        },
        &site.host,
    );
    let pass = decrypt_password(&site.encrypted_password).unwrap_or_default();
    let u_opt = if site.user.trim().is_empty() {
        None
    } else {
        Some(site.user.trim())
    };
    let p_opt = if pass.is_empty() {
        None
    } else {
        Some(pass.as_str())
    };
    let options = site.to_connect_options();

    let raw_entries: Result<Vec<BrowserEntry>, String> = match proto.as_str() {
        "sftp" => {
            let user = u_opt.ok_or_else(|| "SFTP requires a user name.".to_string())?;
            let ssh_options = sftp_options_from(&options, prompter);
            let port = if site.port == 0 { 22 } else { site.port };
            // Pass `Some(&pass)` (including explicit empty password) so password-less accounts work
            // and servers that require a password return a clear authentication error.
            let sftp_pass = Some(pass.as_str());
            SftpClient::new()
                .and_then(|c| c.connect_with_options(&site.host, port, user, sftp_pass, ssh_options))
                .and_then(|mut session| {
                    let res = session.list_directory(&search_path);
                    session.disconnect("browse complete");
                    res
                })
                .map(|list| {
                    list.into_iter()
                        .filter(|e| e.name != "." && e.name != "..")
                        .map(|e| {
                            let ts = i64::from(e.mtime);
                            let is_hidden = crate::core::browser::is_hidden_name(&e.name);
                            BrowserEntry {
                                path: join_remote_path(&search_path, &e.name),
                                name: e.name,
                                is_dir: e.is_directory,
                                size: e.size,
                                modified: format_unix_local(ts),
                                modified_ts: ts,
                                is_hidden,
                            }
                        })
                        .collect()
                })
        }
        "nfs" => {
            let port = if site.port == 0 {
                DEFAULT_NFS_PORT
            } else {
                site.port
            };
            let url = format!(
                "nfs://{}{}{}",
                site.host,
                if port == DEFAULT_NFS_PORT {
                    String::new()
                } else {
                    format!(":{}", port)
                },
                search_path
            );
            match RemoteEndpoint::parse(&url) {
                RemoteEndpoint::Nfs3 {
                    host,
                    port,
                    mount_port,
                    export,
                    path,
                    uid,
                    gid,
                } => NfsClient::new()
                    .and_then(|c| {
                        c.connect_with_timeout(
                            &host,
                            port,
                            mount_port,
                            &export,
                            uid,
                            gid,
                            u64::from(options.timeout_secs.max(5)),
                        )
                    })
                    .and_then(|mut session| {
                        let res = session.list_directory(&path);
                        session.disconnect("browse complete");
                        res
                    })
                    .map(|list| {
                        list.into_iter()
                            .filter(|e| e.name != "." && e.name != "..")
                            .map(|e| {
                                let ts = i64::from(e.mtime);
                                let is_hidden = crate::core::browser::is_hidden_name(&e.name);
                                BrowserEntry {
                                    path: join_remote_path(&search_path, &e.name),
                                    name: e.name,
                                    is_dir: e.is_directory,
                                    size: e.size,
                                    modified: format_unix_local(ts),
                                    modified_ts: ts,
                                    is_hidden,
                                }
                            })
                            .collect()
                    }),
                _ => Err(format!("NFS URL could not be parsed: {}", url)),
            }
        }
        "webdav" | "webdavs" => {
            let use_ssl = proto == "webdavs" || site.use_ssl;
            let port = if site.port == 0 {
                if use_ssl { 443 } else { 80 }
            } else {
                site.port
            };
            crate::core::remote::webdav::WebDavSession::connect(
                &site.host,
                port,
                use_ssl,
                u_opt,
                p_opt,
                site.accept_untrusted_certs,
                "/",
                options.timeout_secs.max(10),
            )
            .and_then(|session| {
                session.probe_path(&search_path)?;
                session.list_directory(&search_path)
            })
            .map(|list| {
                list.into_iter()
                    .filter(|e| e.name != "." && e.name != "..")
                    .map(|e| {
                        let ts = e.modified_unix.unwrap_or(0);
                        let is_hidden = crate::core::browser::is_hidden_name(&e.name);
                        BrowserEntry {
                            path: join_remote_path(&search_path, &e.name),
                            name: e.name,
                            is_dir: e.is_directory,
                            size: e.size,
                            modified: format_unix_local(ts),
                            modified_ts: ts,
                            is_hidden,
                        }
                    })
                    .collect()
            })
        }
        _ => {
            // FTP / FTPS
            let use_ssl =
                proto == "ftps_explicit" || proto == "ftps_implicit" || site.use_ssl;
            let port = if site.port == 0 {
                if proto == "ftps_implicit" { 990 } else { 21 }
            } else {
                site.port
            };
            let mut resolved_ftp_path = search_path.clone();
            let ftp_res: Result<Vec<BrowserEntry>, String> = FtpClient::new().and_then(|c| {
                let session = c.connect_with_options(
                    &site.host,
                    port,
                    u_opt,
                    p_opt,
                    use_ssl,
                    options,
                )?;
                let (resolved_dir, list) = session.list_directory_for_browser(&search_path)?;
                resolved_ftp_path = normalize_remote_path_for_host(&resolved_dir, &site.host);
                Ok(list
                    .into_iter()
                    .filter(|e| e.name != "." && e.name != "..")
                    .map(|e| {
                        let ts = e.modified_unix_secs().unwrap_or(0);
                        let is_hidden = crate::core::browser::is_hidden_name(&e.name);
                        BrowserEntry {
                            path: join_remote_path(&resolved_ftp_path, &e.name),
                            name: e.name,
                            is_dir: e.is_directory,
                            size: e.size,
                            modified: format_unix_local(ts),
                            modified_ts: ts,
                            is_hidden,
                        }
                    })
                    .collect())
            });
            return ftp_res
                .map(|list| {
                    let (entries, truncated) = sort_and_cap(list, limit);
                    (resolved_ftp_path, entries, truncated)
                })
                .map_err(|e| mask_url_password(&e));
        }
    };

    raw_entries
        .map(|list| {
            let (entries, truncated) = sort_and_cap(list, limit);
            (search_path, entries, truncated)
        })
        .map_err(|e| mask_url_password(&e))
}

fn site_creds<'a>(
    site: &'a FtpSite,
    pass_buf: &'a str,
) -> (Option<&'a str>, Option<&'a str>) {
    let u = if site.user.trim().is_empty() {
        None
    } else {
        Some(site.user.trim())
    };
    let p = if pass_buf.is_empty() {
        None
    } else {
        Some(pass_buf)
    };
    (u, p)
}

fn build_nfs_url(site: &FtpSite, path: &str) -> String {
    let port = if site.port == 0 {
        DEFAULT_NFS_PORT
    } else {
        site.port
    };
    format!(
        "nfs://{}{}{}",
        site.host,
        if port == DEFAULT_NFS_PORT {
            String::new()
        } else {
            format!(":{}", port)
        },
        normalize_remote_path(path)
    )
}

/// Creates a remote directory under `parent_path` on `site` and returns the created path.
pub fn create_remote_dir(
    site: &FtpSite,
    parent_path: &str,
    name: &str,
    prompter: Option<Box<dyn HostKeyPrompter>>,
) -> Result<String, String> {
    let valid = crate::core::browser::validate_entry_name(name)?;
    let proto = site.protocol.to_ascii_lowercase();
    if proto == "unc" {
        let base = if parent_path.trim().is_empty() {
            &site.remote_path
        } else {
            parent_path
        };
        return crate::core::browser::create_local_dir(base, valid);
    }

    let parent = normalize_remote_path(if parent_path.trim().is_empty() {
        &site.remote_path
    } else {
        parent_path
    });
    let target = join_remote_path(&parent, valid);
    let pass = decrypt_password(&site.encrypted_password).unwrap_or_default();
    let (u_opt, p_opt) = site_creds(site, &pass);
    let options = site.to_connect_options();

    let res: Result<(), String> = match proto.as_str() {
        "sftp" => {
            let user = u_opt.ok_or_else(|| "SFTP requires a user name.".to_string())?;
            let ssh_options = sftp_options_from(&options, prompter);
            let port = if site.port == 0 { 22 } else { site.port };
            // Pass `Some(&pass)` (including explicit empty password) so password-less accounts work
            // and servers that require a password return a clear authentication error.
            let sftp_pass = Some(pass.as_str());
            SftpClient::new()
                .and_then(|c| c.connect_with_options(&site.host, port, user, sftp_pass, ssh_options))
                .and_then(|mut session| {
                    let r = session.create_directory(&target);
                    session.disconnect("mkdir complete");
                    r
                })
        }
        "nfs" => {
            let url = build_nfs_url(site, &target);
            match RemoteEndpoint::parse(&url) {
                RemoteEndpoint::Nfs3 {
                    host,
                    port,
                    mount_port,
                    export,
                    path,
                    uid,
                    gid,
                } => NfsClient::new()
                    .and_then(|c| {
                        c.connect_with_timeout(
                            &host,
                            port,
                            mount_port,
                            &export,
                            uid,
                            gid,
                            u64::from(options.timeout_secs.max(5)),
                        )
                    })
                    .and_then(|mut session| {
                        let r = session.create_directory(&path);
                        session.disconnect("mkdir complete");
                        r
                    }),
                _ => Err(format!("NFS URL could not be parsed: {}", url)),
            }
        }
        "webdav" | "webdavs" => {
            let use_ssl = proto == "webdavs" || site.use_ssl;
            let port = if site.port == 0 {
                if use_ssl { 443 } else { 80 }
            } else {
                site.port
            };
            crate::core::remote::webdav::WebDavSession::connect(
                &site.host,
                port,
                use_ssl,
                u_opt,
                p_opt,
                site.accept_untrusted_certs,
                "/",
                options.timeout_secs.max(10),
            )
            .and_then(|session| {
                session.probe()?;
                session.create_directory_all(&target)
            })
        }
        _ => {
            let use_ssl =
                proto == "ftps_explicit" || proto == "ftps_implicit" || site.use_ssl;
            let port = if site.port == 0 {
                if proto == "ftps_implicit" { 990 } else { 21 }
            } else {
                site.port
            };
            FtpClient::new().and_then(|c| {
                let session = c.connect_with_options(
                    &site.host,
                    port,
                    u_opt,
                    p_opt,
                    use_ssl,
                    options,
                )?;
                session.create_directory(&target)
            })
        }
    };

    res.map(|()| target).map_err(|e| mask_url_password(&e))
}

/// Renames a remote file or directory from `old_path` to `new_name` in the same folder.
pub fn rename_remote_entry(
    site: &FtpSite,
    old_path: &str,
    new_name: &str,
    prompter: Option<Box<dyn HostKeyPrompter>>,
) -> Result<String, String> {
    let valid = crate::core::browser::validate_entry_name(new_name)?;
    let proto = site.protocol.to_ascii_lowercase();
    if proto == "unc" {
        return crate::core::browser::rename_local_entry(old_path, valid);
    }

    let norm_old = normalize_remote_path(old_path);
    let Some(parent) = parent_remote_path(&norm_old) else {
        return Err("Cannot rename the remote root directory.".to_string());
    };
    let new_path = join_remote_path(&parent, valid);
    if new_path == norm_old {
        return Ok(new_path);
    }
    let pass = decrypt_password(&site.encrypted_password).unwrap_or_default();
    let (u_opt, p_opt) = site_creds(site, &pass);
    let options = site.to_connect_options();

    let res: Result<(), String> = match proto.as_str() {
        "sftp" => {
            let user = u_opt.ok_or_else(|| "SFTP requires a user name.".to_string())?;
            let ssh_options = sftp_options_from(&options, prompter);
            let port = if site.port == 0 { 22 } else { site.port };
            // Pass `Some(&pass)` (including explicit empty password) so password-less accounts work
            // and servers that require a password return a clear authentication error.
            let sftp_pass = Some(pass.as_str());
            SftpClient::new()
                .and_then(|c| c.connect_with_options(&site.host, port, user, sftp_pass, ssh_options))
                .and_then(|mut session| {
                    let r = session.rename_file(&norm_old, &new_path);
                    session.disconnect("rename complete");
                    r
                })
        }
        "nfs" => {
            let old_url = build_nfs_url(site, &norm_old);
            let new_url = build_nfs_url(site, &new_path);
            match (
                RemoteEndpoint::parse(&old_url),
                RemoteEndpoint::parse(&new_url),
            ) {
                (
                    RemoteEndpoint::Nfs3 {
                        host,
                        port,
                        mount_port,
                        export,
                        path: old_rel,
                        uid,
                        gid,
                    },
                    RemoteEndpoint::Nfs3 { path: new_rel, .. },
                ) => {
                    if old_rel == "/" || old_rel.is_empty() {
                        Err("Cannot rename the NFS export root.".to_string())
                    } else {
                        NfsClient::new()
                            .and_then(|c| c.connect(&host, port, mount_port, &export, uid, gid))
                            .and_then(|mut session| {
                                let r = session.rename_file(&old_rel, &new_rel);
                                session.disconnect("rename complete");
                                r
                            })
                    }
                }
                _ => Err(format!("NFS URL could not be parsed: {}", old_url)),
            }
        }
        "webdav" | "webdavs" => {
            let use_ssl = proto == "webdavs" || site.use_ssl;
            let port = if site.port == 0 {
                if use_ssl { 443 } else { 80 }
            } else {
                site.port
            };
            crate::core::remote::webdav::WebDavSession::connect(
                &site.host,
                port,
                use_ssl,
                u_opt,
                p_opt,
                site.accept_untrusted_certs,
                "/",
                options.timeout_secs.max(10),
            )
            .and_then(|session| {
                session.probe()?;
                session.rename(&norm_old, &new_path)
            })
        }
        _ => {
            let use_ssl =
                proto == "ftps_explicit" || proto == "ftps_implicit" || site.use_ssl;
            let port = if site.port == 0 {
                if proto == "ftps_implicit" { 990 } else { 21 }
            } else {
                site.port
            };
            FtpClient::new().and_then(|c| {
                let session = c.connect_with_options(
                    &site.host,
                    port,
                    u_opt,
                    p_opt,
                    use_ssl,
                    options,
                )?;
                session.rename_file(&norm_old, &new_path)
            })
        }
    };

    res.map(|()| new_path).map_err(|e| mask_url_password(&e))
}

/// Deletes a remote file or directory at `target_path`.
pub fn delete_remote_entry(
    site: &FtpSite,
    target_path: &str,
    is_dir: bool,
    prompter: Option<Box<dyn HostKeyPrompter>>,
) -> Result<(), String> {
    let proto = site.protocol.to_ascii_lowercase();
    if proto == "unc" {
        return crate::core::browser::delete_local_entry(target_path, is_dir);
    }

    let norm = normalize_remote_path(target_path);
    if norm == "/" {
        return Err("Cannot delete the remote root directory.".to_string());
    }
    let pass = decrypt_password(&site.encrypted_password).unwrap_or_default();
    let (u_opt, p_opt) = site_creds(site, &pass);
    let options = site.to_connect_options();

    let res: Result<(), String> = match proto.as_str() {
        "sftp" => {
            let user = u_opt.ok_or_else(|| "SFTP requires a user name.".to_string())?;
            let ssh_options = sftp_options_from(&options, prompter);
            let port = if site.port == 0 { 22 } else { site.port };
            // Pass `Some(&pass)` (including explicit empty password) so password-less accounts work
            // and servers that require a password return a clear authentication error.
            let sftp_pass = Some(pass.as_str());
            SftpClient::new()
                .and_then(|c| c.connect_with_options(&site.host, port, user, sftp_pass, ssh_options))
                .and_then(|mut session| {
                    let r = if is_dir {
                        session.remove_directory(&norm)
                    } else {
                        session.remove_file(&norm)
                    };
                    session.disconnect("delete complete");
                    r
                })
        }
        "nfs" => {
            let url = build_nfs_url(site, &norm);
            match RemoteEndpoint::parse(&url) {
                RemoteEndpoint::Nfs3 {
                    host,
                    port,
                    mount_port,
                    export,
                    path,
                    uid,
                    gid,
                } => {
                    if path == "/" || path.is_empty() {
                        Err("Cannot delete the NFS export root.".to_string())
                    } else {
                        NfsClient::new()
                            .and_then(|c| c.connect(&host, port, mount_port, &export, uid, gid))
                            .and_then(|mut session| {
                                let r = if is_dir {
                                    session.remove_directory(&path)
                                } else {
                                    session.remove_file(&path)
                                };
                                session.disconnect("delete complete");
                                r
                            })
                    }
                }
                _ => Err(format!("NFS URL could not be parsed: {}", url)),
            }
        }
        "webdav" | "webdavs" => {
            let use_ssl = proto == "webdavs" || site.use_ssl;
            let port = if site.port == 0 {
                if use_ssl { 443 } else { 80 }
            } else {
                site.port
            };
            crate::core::remote::webdav::WebDavSession::connect(
                &site.host,
                port,
                use_ssl,
                u_opt,
                p_opt,
                site.accept_untrusted_certs,
                "/",
                options.timeout_secs.max(10),
            )
            .and_then(|session| {
                session.probe()?;
                session.delete(&norm)
            })
        }
        _ => {
            let use_ssl =
                proto == "ftps_explicit" || proto == "ftps_implicit" || site.use_ssl;
            let port = if site.port == 0 {
                if proto == "ftps_implicit" { 990 } else { 21 }
            } else {
                site.port
            };
            FtpClient::new().and_then(|c| {
                let session = c.connect_with_options(
                    &site.host,
                    port,
                    u_opt,
                    p_opt,
                    use_ssl,
                    options,
                )?;
                if is_dir {
                    session.remove_directory(&norm)
                } else {
                    session.delete_file(&norm)
                }
            })
        }
    };

    res.map_err(|e| mask_url_password(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_site(proto: &str) -> FtpSite {
        FtpSite {
            name: "test".to_string(),
            protocol: proto.to_string(),
            host: "example.com".to_string(),
            port: 21,
            user: "alice".to_string(),
            encrypted_password: String::new(),
            remote_path: "/pub".to_string(),
            passive: true,
            use_ssl: false,
            accept_untrusted_certs: false,
            host_key_policy: 0,
            use_user_known_hosts: true,
            ..FtpSite::default()
        }
    }

    #[test]
    fn pro_gate_checks_sftp_and_webdav() {
        assert_eq!(pro_required_reason(&test_site("ftp"), false), None);
        assert_eq!(pro_required_reason(&test_site("nfs"), false), None);
        assert_eq!(
            pro_required_reason(&test_site("sftp"), false),
            Some("ftp.status.pro_required")
        );
        assert_eq!(
            pro_required_reason(&test_site("webdavs"), false),
            Some("ftp.status.pro_required")
        );
        assert_eq!(pro_required_reason(&test_site("sftp"), true), None);
    }

    #[test]
    fn remote_path_helpers_normalize_join_and_parent() {
        assert_eq!(normalize_remote_path(""), "/");
        assert_eq!(normalize_remote_path("pub/sub/"), "/pub/sub");
        assert_eq!(join_remote_path("/", "a"), "/a");
        assert_eq!(join_remote_path("/pub", "file.txt"), "/pub/file.txt");
        assert_eq!(parent_remote_path("/"), None);
        assert_eq!(parent_remote_path("/pub"), Some("/".to_string()));
        assert_eq!(parent_remote_path("/pub/sub"), Some("/pub".to_string()));
    }
}
