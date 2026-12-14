//! Connecting to a server: internal, then external, then offline.

use std::time::Duration;

use anyhow::Result;
use opensubsonic::{Auth, Client};

use crate::config::{Prefer, ServerConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Internal,
    External,
    Offline,
}

impl Link {
    pub fn label(self) -> &'static str {
        match self {
            Link::Internal => "internal",
            Link::External => "external",
            Link::Offline => "offline",
        }
    }
}

/// The result of connecting. Offline has no client; everything comes from the cache.
#[derive(Clone)]
pub struct Connection {
    pub server: ServerConfig,
    pub client: Option<Client>,
    pub link: Link,
    pub url: String,
    /// What happened along the way, for the log.
    pub notes: Vec<(bool, String)>,
}

/// Short probe for the internal address so a missing LAN fails fast.
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const NORMAL_TIMEOUT: Duration = Duration::from_secs(15);

fn build_client(srv: &ServerConfig, url: &str, auth: Auth) -> Result<Client> {
    let mut http = reqwest::Client::builder().connect_timeout(Duration::from_secs(5));
    if srv.insecure {
        http = http.danger_accept_invalid_certs(true);
    }
    Ok(Client::new(url.trim().trim_end_matches('/'), auth)?
        .with_client_name("subsonicsuckless")
        .with_http_client(http.build()?))
}

fn auth(srv: &ServerConfig) -> Result<Auth> {
    Ok(if !srv.api_key.trim().is_empty() {
        Auth::api_key(srv.api_key.trim())
    } else {
        Auth::token(srv.username.trim(), srv.resolve_password()?)
    })
}

/// Connect following `prefer`. Never fails: unreachable servers fall back to offline.
pub async fn connect(srv: ServerConfig, prefer: Prefer) -> Connection {
    let mut notes = Vec::new();
    let offline = |srv: ServerConfig, notes| Connection { server: srv, client: None, link: Link::Offline, url: String::new(), notes };

    let tries: &[Link] = match prefer {
        Prefer::Auto => &[Link::Internal, Link::External],
        Prefer::Internal => &[Link::Internal],
        Prefer::External => &[Link::External],
        Prefer::Offline => &[],
    };
    if tries.is_empty() {
        notes.push((false, format!("{}: offline mode, cached music only", srv.name)));
        return offline(srv, notes);
    }
    let auth = match auth(&srv) {
        Ok(a) => a,
        Err(e) => {
            notes.push((true, format!("{}: {e:#} — offline mode", srv.name)));
            return offline(srv, notes);
        }
    };

    let candidates: Vec<(Link, String)> = tries
        .iter()
        .map(|l| (*l, if *l == Link::Internal { srv.internal_url.trim() } else { srv.external_url.trim() }.to_string()))
        .collect();
    for (i, (link, url)) in candidates.iter().enumerate() {
        if url.is_empty() {
            notes.push((false, format!("{}: no {} address", srv.name, link.label())));
            continue;
        }
        let client = match build_client(&srv, url, auth.clone()) {
            Ok(c) => c,
            Err(e) => {
                notes.push((true, format!("{} {url}: {e:#}", link.label())));
                continue;
            }
        };
        let last = i + 1 == candidates.len();
        let timeout = if *link == Link::Internal && !last { PROBE_TIMEOUT } else { NORMAL_TIMEOUT };
        match tokio::time::timeout(timeout, client.ping()).await {
            Ok(Ok(())) => {
                notes.push((false, format!("connected to {} via {} ({url})", srv.name, link.label())));
                return Connection { client: Some(client), link: *link, url: url.clone(), notes, server: srv };
            }
            Ok(Err(e)) => notes.push((true, format!("{} {url}: {e}", link.label()))),
            Err(_) => notes.push((true, format!("{} {url}: timed out", link.label()))),
        }
    }
    notes.push((true, format!("{}: no address reachable — offline mode, cached music only", srv.name)));
    offline(srv, notes)
}

/// Ping each configured address once (settings → "test connection").
pub async fn test(srv: ServerConfig) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let auth = match auth(&srv) {
        Ok(a) => a,
        Err(e) => return vec![(true, format!("test {}: {e:#}", srv.name))],
    };
    for (which, url) in [("internal", srv.internal_url.trim()), ("external", srv.external_url.trim())] {
        if url.is_empty() {
            out.push((false, format!("test {}: {which} not set", srv.name)));
            continue;
        }
        let r = match build_client(&srv, url, auth.clone()) {
            Ok(c) => tokio::time::timeout(NORMAL_TIMEOUT, c.ping()).await,
            Err(e) => {
                out.push((true, format!("test {}: {which} {url}: {e:#}", srv.name)));
                continue;
            }
        };
        match r {
            Ok(Ok(())) => out.push((false, format!("test {}: {which} {url} ok", srv.name))),
            Ok(Err(e)) => out.push((true, format!("test {}: {which} {url}: {e}", srv.name))),
            Err(_) => out.push((true, format!("test {}: {which} {url}: timed out", srv.name))),
        }
    }
    out
}
