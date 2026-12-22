//! Mobile BFF (`wefeed-mobile-bff`) calls with the signed app headers.
//!
//! Two transports live here, selected by
//! [`identityMode`](crate::config::Config::identity_mode):
//!
//! - **`"oneroom"`** (default since 0.2.0): randomised
//!   `com.community.oneroom` handset identity ([`crate::identity`]), the
//!   `x-client-build` build tag, a spoofed `x-forwarded-for` IP, a visitor
//!   session bootstrapped via `POST /user-api/visitor-login` (JWT expiry,
//!   `x-user` absorption, one 401/403 refresh) and failover across the mobile
//!   host pool ([`Config::hosts`](crate::config::Config::hosts)) with
//!   redirect/retry-status/`Retry-After` handling.
//! - **`"legacy"`**: the pre-0.2.0 single-host (`mobileBase`) transport with
//!   the fixed `com.community.mbox.in` v3/v4 header set, the ranking-list
//!   token bootstrap and the empty-signature caption quirk — preserved
//!   byte-for-byte so old behaviour can be restored at runtime.

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value};
use std::sync::atomic::Ordering;

use crate::client::MovieBoxClient;
use crate::config::VISITOR_LOGIN_PATH;
use crate::error::{CoreError, Result};
use crate::models::{HomeSection, SearchItem, Season};
use crate::parse::{as_i64, deep_str, get_arr, parse_season, parse_subject, s, try_json};
use crate::session::Session;
use crate::signing::{self, client_info, signature};

/// `Referer` the stream CDNs expect on links resolved through
/// `play-info/v2` (same value the standalone MovieBox client sends).
pub(crate) const STREAM_REFERER: &str = "https://sportslive.wine";

/// HTTP statuses that fail the request over to the next host.
const RETRY_STATUS_CODES: &[u16] = &[406, 407, 429, 500, 502, 503, 504];
/// Response body cap — bigger bodies count as a broken host.
const RESPONSE_CAP_BYTES: usize = 16 * 1024 * 1024;
/// Pause between hosts while failing over.
const HOST_BACKOFF_MS: u64 = 50;
/// Pause after a 429 without a usable `Retry-After`.
const RATE_LIMIT_BACKOFF_MS: u64 = 400;
/// Ceiling for a `Retry-After`-driven pause.
const RATE_LIMIT_BACKOFF_CAP_MS: u64 = 3000;

/// Failure modes of the pool transport, kept structured so the session
/// refresh can recognise 401/403.
enum ReqFail {
    /// Terminal (non-retryable) HTTP status from a host.
    Status(u16),
    /// Every host in the pool failed (network error, bad JSON, retries…).
    HostsExhausted(Option<CoreError>),
    /// A transport error that is not per-host (e.g. the initial builder).
    Other(CoreError),
}

impl From<ReqFail> for CoreError {
    fn from(f: ReqFail) -> Self {
        match f {
            ReqFail::Status(code) => CoreError::Api(format!("mobile HTTP {code}")),
            ReqFail::HostsExhausted(Some(e)) => {
                CoreError::Api(format!("all mobile hosts failed — last: {e}"))
            }
            ReqFail::HostsExhausted(None) => CoreError::Api("all mobile hosts failed".into()),
            ReqFail::Other(e) => e,
        }
    }
}

/// Header lookup that ignores case (like the Dart `_header` helper).
fn header_value<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

/// The `x-user` response header parsed as JSON, when present and valid.
fn x_user_json(h: &HeaderMap) -> Option<Value> {
    let x_user = header_value(h, "x-user")?;
    serde_json::from_str(x_user).ok()
}

/// `x-user` response header → guest-token JSON → `token` field.
pub(crate) fn token_from_x_user(h: &HeaderMap) -> Option<String> {
    let val = x_user_json(h)?;
    let t = val.get("token")?.as_str()?;
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// Insert a header only when both name and value parse (defensive; our values are ASCII).
fn ins(h: &mut HeaderMap, k: &str, v: String) {
    if let (Ok(name), Ok(value)) = (
        HeaderName::from_bytes(k.as_bytes()),
        HeaderValue::from_str(&v),
    ) {
        h.insert(name, value);
    }
}

/// Percent-encode a path/query parameter (subject ids are numeric, but stay safe).
fn enc_id(id: &str) -> String {
    url::form_urlencoded::byte_serialize(id.as_bytes()).collect()
}

/// The `x-play-mode: 2` extra header the plugin sends on some calls.
fn play_mode_header() -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(name) = HeaderName::from_bytes(b"x-play-mode") {
        h.insert(name, HeaderValue::from_static("2"));
    }
    h
}

/// Read at most `cap` bytes of a response body; `None` = broken/oversized.
async fn read_capped_text(mut resp: reqwest::Response, cap: usize) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if buf.len() + chunk.len() > cap {
                    return None;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => return Some(String::from_utf8_lossy(&buf).into_owned()),
            Err(_) => return None,
        }
    }
}

/// Dart-style `s.length > n ? s.substring(0, n) : s` on char boundaries.
fn truncate(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// `data.detailUrl` non-empty helper for the legacy detail retry.
fn has_detail_url(root: &Value) -> bool {
    root.get("data")
        .and_then(Value::as_object)
        .and_then(|d| deep_str(d, "detailUrl", 3))
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

impl MovieBoxClient {
    /// Full signed header set the Android app sends — oneroom flavor when the
    /// randomised identity is active, the legacy v3/v4 flavor otherwise.
    pub(crate) fn mobile_headers(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        v4: bool,
        token: Option<&str>,
    ) -> HeaderMap {
        if let Some(id) = self.identity.as_ref() {
            // ---- oneroom header set (matches the standalone MovieBox client)
            let ts = signing::now_ms();
            let build_tag = signing::client_build_tag(ts);
            let info = signing::inject_build_tag(&id.client_info, &build_tag);
            let key = signing::decode_key(&self.config.secret_b64).unwrap_or_default();
            let mut h = HeaderMap::new();
            ins(&mut h, "user-agent", id.user_agent.clone());
            ins(&mut h, "accept", "application/json".into());
            ins(&mut h, "content-type", "application/json".into());
            ins(&mut h, "connection", "keep-alive".into());
            ins(&mut h, "x-client-token", signing::client_token(ts));
            ins(
                &mut h,
                "x-tr-signature",
                signature(
                    method,
                    "application/json",
                    "application/json",
                    url,
                    body,
                    ts,
                    &key,
                ),
            );
            ins(&mut h, "x-client-build", build_tag);
            ins(&mut h, "x-client-info", info);
            ins(&mut h, "x-client-status", "0".into());
            ins(&mut h, "x-forwarded-for", id.spoofed_ip.clone());
            if let Some(t) = token {
                if !t.trim().is_empty() {
                    ins(&mut h, "authorization", format!("Bearer {t}"));
                }
            }
            h
        } else {
            // ---- legacy header set (0.1.x, unchanged)
            let ct = if body.is_some() {
                "application/json; charset=utf-8"
            } else {
                "application/json"
            };
            let key = signing::decode_key(&self.config.secret_b64).unwrap_or_default();
            let mut h = HeaderMap::new();
            ins(
                &mut h,
                "user-agent",
                if v4 {
                    self.config.ua_v4.clone()
                } else {
                    self.config.ua_v3.clone()
                },
            );
            ins(&mut h, "accept", "application/json".into());
            ins(&mut h, "content-type", ct.into());
            ins(&mut h, "connection", "keep-alive".into());
            ins(
                &mut h,
                "x-client-token",
                signing::client_token(signing::now_ms()),
            );
            ins(
                &mut h,
                "x-tr-signature",
                signature(
                    method,
                    "application/json",
                    ct,
                    url,
                    body,
                    signing::now_ms(),
                    &key,
                ),
            );
            ins(
                &mut h,
                "x-client-info",
                client_info(
                    v4,
                    &self.device_id,
                    if v4 {
                        self.config.client_info_v4.as_deref()
                    } else {
                        self.config.client_info_v3.as_deref()
                    },
                ),
            );
            ins(&mut h, "x-client-status", "0".into());
            if let Some(t) = token {
                if !t.trim().is_empty() {
                    ins(&mut h, "authorization", format!("Bearer {t}"));
                }
            }
            h
        }
    }

    // ---------------------------------------------------------------- session

    /// Session token for signed mobile calls, bootstrapping when needed.
    ///
    /// Oneroom mode: `visitor-login` first (JWT expiry rules the cache),
    /// falling back to the 0.1.x ranking-list bootstrap. Legacy mode: the
    /// ranking-list bootstrap with the `guestTokenTtlMs` cache. Returns
    /// `Ok(None)` when no token could be obtained but the transport is fine —
    /// callers then proceed without a bearer, exactly like 0.1.x.
    pub(crate) async fn ensure_session(&self) -> Result<Option<String>> {
        if let Some(sess) = self.session.lock().await.as_ref() {
            if sess.is_valid() {
                return Ok(Some(sess.token.clone()));
            }
        }

        let _guard = self.init_lock.lock().await;

        if let Some(sess) = self.session.lock().await.as_ref() {
            if sess.is_valid() {
                return Ok(Some(sess.token.clone()));
            }
        }

        // oneroom: explicit visitor session
        if self.identity.is_some() {
            if let Ok(sess) = self.visitor_login().await {
                let token = sess.token.clone();
                *self.session.lock().await = Some(sess);
                return Ok(Some(token));
            }
        }

        // legacy / fallback: x-user from the ranking-list bootstrap
        match self.legacy_bootstrap().await {
            Ok(token) => {
                let ttl_secs = (self.config.guest_token_ttl_ms / 1000).max(1);
                let mut sess = Session::from_token(token, None);
                // clamp to the TTL like the 0.1.x guest cache did
                let ttl_exp = sess.created_at.saturating_add(ttl_secs);
                sess.expires_at = Some(sess.expires_at.map_or(ttl_exp, |exp| exp.min(ttl_exp)));
                let token = sess.token.clone();
                *self.session.lock().await = Some(sess);
                Ok(Some(token))
            }
            Err(e) => Err(e),
        }
    }

    /// Visitor session from `POST /wefeed-mobile-bff/user-api/visitor-login`.
    async fn visitor_login(&self) -> Result<Session> {
        let (root, _) = self
            .request_hosts(
                "POST",
                VISITOR_LOGIN_PATH,
                Some("{}"),
                None,
                HeaderMap::new(),
                true,
            )
            .await
            .map_err(CoreError::from)?;

        let token = root
            .get("token")
            .or_else(|| root.get("data").and_then(|d| d.get("token")))
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| CoreError::Api("visitor-login response had no token".into()))?
            .to_string();

        let uid_src = root
            .get("uid")
            .or_else(|| root.get("userId"))
            .or_else(|| root.get("data").and_then(|d| d.get("uid")))
            .or_else(|| root.get("data").and_then(|d| d.get("userId")));
        let explicit_uid = uid_src.and_then(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        });

        Ok(Session::from_token(token, explicit_uid))
    }

    /// 0.1.x token bootstrap: signed GET of `tokenUrl`, token from `x-user`.
    async fn legacy_bootstrap(&self) -> Result<String> {
        let url = self.config.token_url.clone();
        let r = self
            .http
            .get(&url)
            .headers(self.mobile_headers("GET", &url, None, false, None))
            .send()
            .await?;
        token_from_x_user(r.headers())
            .ok_or_else(|| CoreError::Api("no x-user token from the ranking-list bootstrap".into()))
    }

    /// Cached session token without refreshing, any age (mirrors the old
    /// `_guest` read used for the h5 token handoff).
    pub(crate) async fn current_token(&self) -> Option<String> {
        self.session
            .lock()
            .await
            .as_ref()
            .map(|sess| sess.token.clone())
    }

    /// Drop the session when it is still the one that got rejected.
    pub(crate) async fn invalidate_session_if(&self, sent: &str) {
        let mut guard = self.session.lock().await;
        if guard.as_ref().is_some_and(|sess| sess.token == sent) {
            *guard = None;
        }
    }

    /// Absorb a fresher `x-user` token into the session (oneroom mode only —
    /// legacy keeps its 0.1.x token flow untouched). A candidate whose JWT
    /// expires sooner than the current one is skipped, so a stale echo of an
    /// older response cannot downgrade the session.
    async fn absorb_x_user(&self, headers: &HeaderMap) {
        if self.identity.is_none() {
            return;
        }
        let Some(val) = x_user_json(headers) else {
            return;
        };
        let Some(token) = val
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        else {
            return;
        };
        let uid = val.get("uid").or_else(|| val.get("userId")).and_then(|v| {
            v.as_str()
                .map(|s| s.to_string())
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        });
        let candidate = Session::from_token(token.to_string(), uid);
        let mut guard = self.session.lock().await;
        let downgrade = match (guard.as_ref(), candidate.expires_at) {
            (Some(current), Some(new_exp)) => {
                current.expires_at.is_some_and(|cur_exp| new_exp < cur_exp)
            }
            _ => false,
        };
        if !downgrade {
            *guard = Some(candidate);
        }
    }

    // -------------------------------------------------------------- transport

    /// One signed request, failing over across [`Config::hosts`] — the
    /// transport layer shared by every oneroom-mode call.
    ///
    /// Returns the parsed JSON root plus the `x-user` token of the winning
    /// response. Redirects, retryable statuses (406/407/429/5xx) and
    /// transport/JSON errors advance to the next host; other non-2xx
    /// statuses are terminal. The pool start index rotates after failures so
    /// the last-known-good host is tried first next time.
    async fn request_hosts(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
        token: Option<&str>,
        extra: HeaderMap,
        v4: bool,
    ) -> std::result::Result<(Value, Option<String>), ReqFail> {
        let hosts = self.config.hosts();
        if hosts.is_empty() {
            return Err(ReqFail::Other(CoreError::Api(
                "no mobile hosts configured".into(),
            )));
        }
        let start = self.active_host.load(Ordering::Relaxed);
        let mut backoff_ms = HOST_BACKOFF_MS;
        let mut last: Option<CoreError> = None;

        for i in 0..hosts.len() {
            if i > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                backoff_ms = HOST_BACKOFF_MS;
            }
            let idx = (start + i) % hosts.len();
            let url = format!("{}{}", hosts[idx], path_and_query);

            let mut headers = self.mobile_headers(method, &url, body, v4, token);
            for (k, v) in extra.iter() {
                headers.insert(k.clone(), v.clone());
            }

            let mut builder = if method == "POST" {
                self.http.post(&url)
            } else {
                self.http.get(&url)
            };
            builder = builder.headers(headers);
            if let Some(b) = body {
                builder = builder.body(b.to_string());
            }

            match builder.send().await {
                Ok(resp) => {
                    self.absorb_x_user(resp.headers()).await;
                    let x_user = token_from_x_user(resp.headers());
                    let status = resp.status().as_u16();

                    if resp.status().is_redirection() {
                        self.active_host
                            .store((idx + 1) % hosts.len(), Ordering::Relaxed);
                        last = Some(CoreError::Api(format!("host returned redirect {status}")));
                        continue;
                    }

                    if RETRY_STATUS_CODES.contains(&status) {
                        self.active_host
                            .store((idx + 1) % hosts.len(), Ordering::Relaxed);
                        if status == 429 {
                            backoff_ms = resp
                                .headers()
                                .get(reqwest::header::RETRY_AFTER)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|v| v.parse::<u64>().ok())
                                .map(|secs| (secs * 1000).min(RATE_LIMIT_BACKOFF_CAP_MS))
                                .unwrap_or(RATE_LIMIT_BACKOFF_MS);
                        }
                        last = Some(CoreError::Api(format!("host returned status {status}")));
                        continue;
                    }

                    self.active_host.store(idx, Ordering::Relaxed);

                    match read_capped_text(resp, RESPONSE_CAP_BYTES).await {
                        Some(text) => {
                            if !status_is_success(status) {
                                return Err(ReqFail::Status(status));
                            }
                            match serde_json::from_str::<Value>(&text) {
                                Ok(v) => return Ok((v, x_user)),
                                Err(e) => {
                                    last = Some(e.into());
                                    continue;
                                }
                            }
                        }
                        None => {
                            last = Some(CoreError::Api("response read failed".into()));
                            continue;
                        }
                    }
                }
                Err(e) => {
                    self.active_host
                        .store((idx + 1) % hosts.len(), Ordering::Relaxed);
                    last = Some(e.into());
                    continue;
                }
            }
        }

        Err(ReqFail::HostsExhausted(last))
    }

    /// Signed request with the session token attached and one automatic
    /// 401/403 refresh — the entry point every oneroom-mode caller uses.
    async fn mobile_request(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&str>,
        extra: HeaderMap,
    ) -> Result<Value> {
        let token = self.ensure_session().await?;
        match self
            .request_hosts(
                method,
                path_and_query,
                body,
                token.as_deref(),
                extra.clone(),
                true,
            )
            .await
        {
            Err(ReqFail::Status(401 | 403)) => {
                if let Some(sent) = token.as_deref() {
                    self.invalidate_session_if(sent).await;
                }
                let fresh = self.ensure_session().await?;
                self.request_hosts(method, path_and_query, body, fresh.as_deref(), extra, true)
                    .await
                    .map(|(v, _)| v)
                    .map_err(CoreError::from)
            }
            result => result.map(|(v, _)| v).map_err(CoreError::from),
        }
    }

    /// 0.1.x-style single-host signed call (legacy identity mode).
    async fn legacy_call(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        v4: bool,
        token: Option<&str>,
        extra: HeaderMap,
    ) -> Result<(Value, Option<String>)> {
        let url = format!("{}{}", self.config.mobile_base, path);
        let mut h = self.mobile_headers(method, &url, body, v4, token);
        for (k, v) in extra.iter() {
            h.insert(k.clone(), v.clone());
        }
        let mut builder = if method == "POST" {
            self.http.post(&url)
        } else {
            self.http.get(&url)
        };
        builder = builder.headers(h);
        if let Some(b) = body {
            builder = builder.body(b.to_string());
        }
        let resp = builder.send().await?;
        let x_user = token_from_x_user(resp.headers());
        let status = resp.status().as_u16();
        let text = resp.text().await?;
        if status != 200 {
            return Err(CoreError::Api(format!(
                "mobile HTTP {status}: {}",
                truncate(&text, 140)
            )));
        }
        let root: Value = serde_json::from_str(&text)?;
        Ok((root, x_user))
    }

    /// Authenticated GET routed through the active transport.
    pub(crate) async fn get_root_auth(&self, path: &str, extra: HeaderMap) -> Result<Value> {
        if self.identity.is_some() {
            self.mobile_request("GET", path, None, extra).await
        } else {
            let token = self.ensure_session().await?;
            self.legacy_call("GET", path, None, false, token.as_deref(), extra)
                .await
                .map(|(v, _)| v)
        }
    }

    /// Unauthenticated GET (no bearer in legacy mode) routed through the
    /// active transport.
    async fn get_root_anon(&self, path: &str, extra: HeaderMap) -> Result<Value> {
        if self.identity.is_some() {
            self.mobile_request("GET", path, None, extra).await
        } else {
            self.legacy_call("GET", path, None, false, None, extra)
                .await
                .map(|(v, _)| v)
        }
    }

    /// Authenticated POST routed through the active transport.
    async fn post_root_auth(&self, path: &str, body: &str, extra: HeaderMap) -> Result<Value> {
        if self.identity.is_some() {
            self.mobile_request("POST", path, Some(body), extra).await
        } else {
            let token = self.ensure_session().await?;
            self.legacy_call("POST", path, Some(body), false, token.as_deref(), extra)
                .await
                .map(|(v, _)| v)
        }
    }

    // ------------------------------------------------------------------ home

    /// Mobile BFF `tab-operating` (the plugin's mainPage source).
    pub(crate) async fn home_mobile(&self) -> Result<Vec<HomeSection>> {
        let path = "/wefeed-mobile-bff/tab-operating?page=1&tabId=0&version=";
        let body = self
            .get_root_anon(path, play_mode_header())
            .await?
            .to_string();
        let root = try_json(&body);
        let data = root
            .as_ref()
            .and_then(|r| r.get("data"))
            .and_then(Value::as_object);
        let items = get_arr(data.and_then(|d| d.get("items")));
        let block_adult = self.block_adult();

        let mut out = Vec::new();
        for section in items {
            let raw_title = s(section, "title");
            let title = if raw_title.to_lowercase() == "banner" {
                "Top Picks".to_string()
            } else {
                raw_title
            };
            if title.trim().is_empty() {
                continue;
            }
            let section_type = s(section, "type");
            let mut media = Vec::new();
            match section_type.as_str() {
                "BANNER" => {
                    let banners = section
                        .get("banner")
                        .and_then(Value::as_object)
                        .and_then(|b| b.get("banners"));
                    for b in get_arr(banners) {
                        if let Some(sub) = b.get("subject").and_then(Value::as_object) {
                            if let Some(m) = parse_subject(sub, "", block_adult) {
                                media.push(m);
                            }
                        }
                    }
                }
                "SUBJECTS_MOVIE" | "SUBJECTS_TV" | "APPOINTMENT_LIST" => {
                    for sub in get_arr(section.get("subjects")) {
                        if let Some(m) = parse_subject(sub, "", block_adult) {
                            media.push(m);
                        }
                    }
                }
                "CUSTOM" => {
                    let customs = section
                        .get("customData")
                        .and_then(Value::as_object)
                        .and_then(|d| d.get("items"));
                    for c in get_arr(customs) {
                        if let Some(sub) = c.get("subject").and_then(Value::as_object) {
                            if let Some(m) = parse_subject(sub, "", block_adult) {
                                media.push(m);
                            }
                        }
                    }
                }
                _ => {}
            }
            if !media.is_empty() {
                out.push(HomeSection::new(
                    title,
                    media,
                    false,
                    section_type == "BANNER",
                ));
            }
        }
        if out.is_empty() {
            return Err(CoreError::Api("tab-operating returned no sections".into()));
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- search

    /// Legacy mobile search (used as the h5 fallback path).
    pub(crate) async fn search_mobile(&self, query: &str) -> Result<Vec<SearchItem>> {
        let path = "/wefeed-mobile-bff/subject-api/search/v2";
        let body = serde_json::json!({ "page": 1, "perPage": 20, "keyword": query }).to_string();
        let text = self
            .post_root_auth(path, &body, HeaderMap::new())
            .await?
            .to_string();
        let root = try_json(&text);
        let data = root
            .as_ref()
            .and_then(|r| r.get("data"))
            .and_then(Value::as_object);
        let mut out = Vec::new();
        for grp in get_arr(data.and_then(|d| d.get("results"))) {
            for sub in get_arr(grp.get("subjects")) {
                let id = s(sub, "subjectId");
                let title = s(sub, "title");
                if id.is_empty() || title.is_empty() {
                    continue;
                }
                out.push(SearchItem {
                    id,
                    title,
                    is_series: as_i64(sub.get("subjectType")) == Some(2),
                    detail_path: deep_str(sub, "detailPath", 3).unwrap_or_default(),
                });
            }
        }
        Ok(out)
    }

    // --------------------------------------------------------------- seasons

    /// Season list of a series (mobile season-info).
    pub(crate) async fn seasons_impl(&self, subject_id: &str) -> Result<Vec<Season>> {
        let path = format!(
            "/wefeed-mobile-bff/subject-api/season-info?subjectId={}",
            enc_id(subject_id)
        );
        let text = self
            .get_root_auth(&path, HeaderMap::new())
            .await?
            .to_string();
        let root = try_json(&text);
        let data = root
            .as_ref()
            .and_then(|r| r.get("data"))
            .and_then(Value::as_object);
        let seasons_val = data
            .and_then(|d| d.get("seasons"))
            .or_else(|| root.as_ref().and_then(|r| r.get("seasons")));
        let mut out: Vec<Season> = get_arr(seasons_val)
            .into_iter()
            .filter_map(parse_season)
            .collect();
        out.sort_by_key(|s| s.se);
        Ok(out)
    }

    // ---------------------------------------------------------------- detail

    /// Mobile detail call: gives detailPath/detailUrl and the guest token used
    /// for web calls.
    ///
    /// Oneroom mode: one session-authenticated, failover-capable call. Legacy
    /// mode: the 0.1.x flow — v4 headers without a token first, then a v3 +
    /// bearer + `x-play-mode: 2` retry when `data.detailUrl` is missing.
    pub(crate) async fn detail_mobile(
        &self,
        id: &str,
        path_hint: &str,
    ) -> Result<crate::models::Detail> {
        let path = format!(
            "/wefeed-mobile-bff/subject-api/get?subjectId={}",
            enc_id(id)
        );

        let (root, mut x_user): (Value, Option<String>) = if self.identity.is_some() {
            let v = self
                .mobile_request("GET", &path, None, HeaderMap::new())
                .await?;
            let t = self.current_token().await;
            (v, t)
        } else {
            let (v, x) = self
                .legacy_call("GET", &path, None, true, None, HeaderMap::new())
                .await?;
            let mut winner = (v, x);
            if !has_detail_url(&winner.0) {
                let token = self.ensure_session().await?;
                if let Ok((v2, x2)) = self
                    .legacy_call(
                        "GET",
                        &path,
                        None,
                        false,
                        token.as_deref(),
                        play_mode_header(),
                    )
                    .await
                {
                    // Dart keeps the retry result whenever its `data` exists.
                    if v2.get("data").and_then(Value::as_object).is_some() {
                        winner = (v2, x2);
                    }
                }
            }
            winner
        };

        let data = root
            .get("data")
            .and_then(Value::as_object)
            .ok_or_else(|| CoreError::Api("Detail failed (no data in response)".into()))?;

        let subject = data
            .get("subject")
            .and_then(Value::as_object)
            .unwrap_or(data);
        let detail_url = deep_str(data, "detailUrl", 3).unwrap_or_default();

        // The plugin derives both from data.detailUrl: origin = scheme://host,
        // detailPath = last path segment (query stripped).
        let (origin, mut path) = parse_detail_url(&detail_url, &self.config.h5_base);
        if path.is_empty() {
            path = deep_str(data, "detailPath", 3).unwrap_or_default();
        }
        if path.is_empty() {
            path = path_hint.to_string();
        }
        if path.is_empty() {
            // Last resort (unverified endpoint): ask the web detail API by subjectId.
            if let Ok(p) = self.h5_detail_path_by_id(id).await {
                path = p;
            }
        }

        let h5_token = match x_user.take() {
            Some(t) => Some(t),
            None => match self.current_token().await {
                Some(t) => Some(t),
                None => self.ensure_session().await.ok().flatten(),
            },
        };
        Ok(crate::models::Detail {
            id: id.to_string(),
            title: s(subject, "title"),
            detail_path: path,
            h5_base: origin,
            h5_token,
            note: String::new(),
        })
    }

    // -------------------------------------------------------------- captions

    /// Mobile-API GET with the app's signed headers, as used by the caption
    /// loaders.
    ///
    /// Oneroom mode: one normally-signed call (the upstream accepts the
    /// caption endpoints with the full header set). Legacy mode: the 0.1.x
    /// two-attempt loop — empty accept/content-type signature first, the
    /// regular signature as fallback.
    pub(crate) async fn mobile_get(&self, path: &str) -> Option<Map<String, Value>> {
        if self.identity.is_some() {
            let root = self
                .mobile_request("GET", path, None, HeaderMap::new())
                .await
                .ok()?;
            return root.as_object().cloned();
        }
        let token = self.ensure_session().await.ok()?;
        let key = signing::decode_key(&self.config.secret_b64).ok()?;
        for empty_sig in [true, false] {
            let url = format!("{}{}", self.config.mobile_base, path);
            let mut h = self.mobile_headers("GET", &url, None, true, token.as_deref());
            if empty_sig {
                let sig = signature("GET", "", "", &url, None, signing::now_ms(), &key);
                if let Ok(value) = HeaderValue::from_str(&sig) {
                    h.insert(HeaderName::from_static("x-tr-signature"), value);
                }
            }
            match self.http.get(&url).headers(h).send().await {
                Ok(r) => {
                    if !r.status().is_success() {
                        continue;
                    }
                    if let Some(j) = r.text().await.ok().and_then(|t| try_json(&t)) {
                        return Some(j);
                    }
                }
                Err(_) => continue,
            }
        }
        None
    }
}

// --------------------------------------------------------- raw endpoints
// Thin, typed wrappers around the endpoints the standalone MovieBox-TUI
// client uses, exposed so the app (or future stream logic) can reach them
// without waiting for facade-level features. All of them return the complete
// upstream JSON envelope (usually `{code, data, …}`) untouched.

impl MovieBoxClient {
    /// Raw home listing: `GET /wefeed-mobile-bff/tab-operating` for any
    /// tab/page — the endpoint behind [`home`](crate::MovieBoxClient::home).
    ///
    /// Returns the full JSON envelope; the row items sit under
    /// `data.items[]`.
    pub async fn home_page(&self, tab_id: &str, page: u64) -> Result<Value> {
        let path = format!(
            "/wefeed-mobile-bff/tab-operating?page={}&tabId={}&version=",
            page,
            enc_id(tab_id)
        );
        self.get_root_anon(&path, play_mode_header()).await
    }

    /// Play manifest: `GET /wefeed-mobile-bff/subject-api/play-info/v2`.
    ///
    /// `se`/`ep` are omitted from the query when both are `0` (the movie
    /// form). The response's `data.streams[]` carries playable URLs,
    /// resolutions and signed cookies; placeholder/deprecation clips can
    /// appear here too.
    pub async fn play_info_v2(&self, subject_id: &str, se: i64, ep: i64) -> Result<Value> {
        let path = if se == 0 && ep == 0 {
            format!(
                "/wefeed-mobile-bff/subject-api/play-info/v2?subjectId={}",
                enc_id(subject_id)
            )
        } else {
            format!(
                "/wefeed-mobile-bff/subject-api/play-info/v2?subjectId={}&se={}&ep={}",
                enc_id(subject_id),
                se,
                ep
            )
        };
        self.get_root_auth(&path, HeaderMap::new()).await
    }

    /// Episode-scoped resource listing:
    /// `GET /wefeed-mobile-bff/subject-api/resource/v2`.
    ///
    /// The query pins `se`/`epFrom`/`epTo` to the episode, `isVip=true` and
    /// `pagerMode=2`; the response's `list[]` carries resource entries and
    /// `pager` pagination info.
    pub async fn episode_resources(&self, subject_id: &str, se: i64, ep: i64) -> Result<Value> {
        let path = format!(
            "/wefeed-mobile-bff/subject-api/resource/v2?subjectId={}&page=1&perPage=20&all=0&startPosition=1&endPosition=1&pagerMode=2&resolution=0&se={}&epFrom={}&epTo={}&isVip=true",
            enc_id(subject_id),
            se,
            ep,
            ep
        );
        self.get_root_auth(&path, HeaderMap::new()).await
    }

    /// Paginated resource listing:
    /// `GET /wefeed-mobile-bff/subject-api/resource`.
    ///
    /// Movies (`se` = `ep` = `0`) omit the season/episode parameters. Pass a
    /// `resolution` of `0` to leave the quality filter off. Returns the
    /// `list[]` / `pager` envelope.
    pub async fn resource_page(
        &self,
        subject_id: &str,
        se: i64,
        ep: i64,
        resolution: u32,
        page: u64,
    ) -> Result<Value> {
        let res_param = if resolution == 0 {
            String::new()
        } else {
            format!("&resolution={resolution}")
        };
        let path = if se == 0 && ep == 0 {
            format!(
                "/wefeed-mobile-bff/subject-api/resource?subjectId={}&page={}&perPage=20{}",
                enc_id(subject_id),
                page,
                res_param
            )
        } else {
            format!(
                "/wefeed-mobile-bff/subject-api/resource?subjectId={}&se={}&ep={}&page={}&perPage=20{}",
                enc_id(subject_id),
                se,
                ep,
                page,
                res_param
            )
        };
        self.get_root_auth(&path, HeaderMap::new()).await
    }

    /// Placeholder recovery: `GET /wefeed-mobile-bff/subject-api/resource-position/v2`.
    ///
    /// When a resource entry serves a deprecation-notice clip instead of the
    /// real file, this endpoint recovers a direct playable URL for the same
    /// resource. `fail_url` is the notice URL that failed.
    pub async fn resource_position(
        &self,
        subject_id: &str,
        resource_id: &str,
        fail_url: &str,
    ) -> Result<Value> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("subjectId", subject_id)
            .append_pair("resourceId", resource_id)
            .append_pair("failUrl", fail_url)
            .append_pair("failCode", "404")
            .append_pair("resourceNum", "0")
            .append_pair("isVip", "true")
            .finish();
        let path = format!("/wefeed-mobile-bff/subject-api/resource-position/v2?{query}");
        self.get_root_auth(&path, HeaderMap::new()).await
    }

    /// External subtitles for one resource:
    /// `GET /wefeed-mobile-bff/subject-api/get-ext-captions`.
    pub async fn ext_captions(&self, subject_id: &str, resource_id: &str) -> Result<Value> {
        let path = format!(
            "/wefeed-mobile-bff/subject-api/get-ext-captions?subjectId={}&resourceId={}",
            enc_id(subject_id),
            enc_id(resource_id)
        );
        self.get_root_auth(&path, HeaderMap::new()).await
    }
}

/// `origin` (`scheme://host`) and last path segment of a detail URL.
fn parse_detail_url(detail_url: &str, fallback_base: &str) -> (String, String) {
    if detail_url.is_empty() {
        return (fallback_base.to_string(), String::new());
    }
    let origin = match url::Url::parse(detail_url) {
        Ok(u) if !u.scheme().is_empty() && u.host_str().is_some_and(|h| !h.is_empty()) => {
            format!("{}://{}", u.scheme(), u.host_str().unwrap_or_default())
        }
        _ => fallback_base.to_string(),
    };
    let mut path = detail_url.split('?').next().unwrap_or_default().to_string();
    while path.ends_with('/') {
        path.pop();
    }
    if let Some(slash) = path.rfind('/') {
        path = path[slash + 1..].to_string();
    }
    (origin, path)
}

/// `status / 100 == 2` without needing `reqwest::StatusCode`.
fn status_is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_url_origin_and_path() {
        // normal case
        let (o, p) = parse_detail_url(
            "https://m.example.com/movies/some-slug?x=1",
            "https://fallback",
        );
        assert_eq!(o, "https://m.example.com");
        assert_eq!(p, "some-slug");
        // trailing slash stripped before the last-segment cut
        let (_, p) = parse_detail_url(
            "https://m.example.com/movies/some-slug/",
            "https://fallback",
        );
        assert_eq!(p, "some-slug");
        // port is dropped from origin, like the Dart code (scheme://host only)
        let (o, _) = parse_detail_url("https://m.example.com:8443/a/b", "https://fallback");
        assert_eq!(o, "https://m.example.com");
        // not a URL → fallback origin, empty path
        let (o, p) = parse_detail_url("garbage", "https://fallback");
        assert_eq!(o, "https://fallback");
        assert_eq!(p, "garbage"); // no slash → whole string is the "segment"
                                  // empty
        let (o, p) = parse_detail_url("", "https://fallback");
        assert_eq!(o, "https://fallback");
        assert_eq!(p, "");
    }

    #[test]
    fn enc_id_form_encodes() {
        assert_eq!(enc_id("12345"), "12345");
        assert_eq!(enc_id(""), "");
        // form-urlencoded: space becomes '+'
        assert_eq!(enc_id("a b"), "a+b");
    }

    #[test]
    fn resource_position_query_encodes_failed_url() {
        // Pure query-builder check without a client.
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("subjectId", "123")
            .append_pair("resourceId", "456")
            .append_pair(
                "failUrl",
                "https://cdn.example.com/notice.mp4?sign=a+b&t=123",
            )
            .append_pair("failCode", "404")
            .append_pair("resourceNum", "0")
            .append_pair("isVip", "true")
            .finish();
        let url = url::Url::parse(&format!("https://example.com/x?{query}")).unwrap();
        let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(params["subjectId"], "123");
        assert_eq!(params["resourceId"], "456");
        assert_eq!(
            params["failUrl"],
            "https://cdn.example.com/notice.mp4?sign=a+b&t=123"
        );
        assert_eq!(params["failCode"], "404");
        assert_eq!(params["resourceNum"], "0");
        assert_eq!(params["isVip"], "true");
        assert_eq!(params.len(), 6);
    }

    #[tokio::test]
    async fn oneroom_headers_carry_build_tag_and_spoofed_ip() {
        let client = MovieBoxClient::new();
        let headers = client.mobile_headers(
            "GET",
            "https://api6.aoneroom.com/wefeed-mobile-bff/subject-api/get?subjectId=1",
            None,
            true,
            Some("tok"),
        );
        assert_eq!(
            headers.get("user-agent").unwrap().to_str().unwrap(),
            client.identity().unwrap().user_agent
        );
        let info = headers.get("x-client-info").unwrap().to_str().unwrap();
        let parsed: Value = serde_json::from_str(info).expect("client_info is JSON");
        let tag = headers
            .get("x-client-build")
            .and_then(|v| v.to_str().ok())
            .expect("x-client-build present");
        assert_eq!(parsed["X-Client-Build"], tag);
        let (stamp, hash) = tag.split_once('.').unwrap();
        assert!(stamp.len() >= 17);
        assert_eq!(hash.len(), 32);
        assert_eq!(
            headers.get("x-forwarded-for").unwrap().to_str().unwrap(),
            client.identity().unwrap().spoofed_ip
        );
        assert_eq!(
            headers.get("authorization").unwrap().to_str().unwrap(),
            "Bearer tok"
        );
        assert_eq!(
            headers.get("x-client-status").unwrap().to_str().unwrap(),
            "0"
        );
    }

    #[tokio::test]
    async fn legacy_headers_match_the_0_1x_set() {
        let client = crate::client::MovieBoxClient::with_config(
            crate::config::Config::from_json(r#"{"identityMode":"legacy"}"#).unwrap(),
        );
        assert!(client.identity().is_none());
        let headers = client.mobile_headers(
            "POST",
            "https://api3.aoneroom.com/wefeed-mobile-bff/subject-api/search/v2",
            Some("{}"),
            false,
            None,
        );
        assert_eq!(
            headers.get("user-agent").unwrap().to_str().unwrap(),
            crate::config::DEFAULT_UA_V3
        );
        assert_eq!(
            headers.get("content-type").unwrap().to_str().unwrap(),
            "application/json; charset=utf-8"
        );
        assert!(headers.get("x-client-build").is_none());
        assert!(headers.get("x-forwarded-for").is_none());
        assert!(headers.get("x-client-info").is_some());
        assert!(headers.get("x-tr-signature").is_some());
    }
}
