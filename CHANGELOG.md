# Changelog

## 0.2.0 — protocol sync with the standalone MovieBox client

The upstream now serves the mobile BFF through a rotating host pool and only
accepts requests signed as the **`com.community.oneroom`** app with a
build-tagged header set. This release ports that protocol (as implemented by
the standalone MovieBox-TUI client, `mesamirh/MovieBox-Tui`) into the core,
adds failover and a proper visitor session, and exposes the extra stream
endpoints as raw methods. Public API and all JSON shapes are unchanged; the
compiled-in defaults change.

### Protocol / signing

- New default identity: randomised `com.community.oneroom` handset
  (random Redmi model, Android 9–13, GAID, network, timezone; UA
  `Cronet/135.0.7012.3`) generated once per client — replaces the fixed
  `com.community.mbox.in` v3/v4 blobs. `x-client-info` now carries
  `sp_code:"40401"` and `X-Play-Mode:"2"`.
- New headers on every signed mobile call: `x-client-build`
  (`stamp.md5(cert + "oneroom" + stamp)` over the stock certificate hash),
  the matching `X-Client-Build` key injected into `x-client-info`, and a
  spoofed `x-forwarded-for` Indian IP.
- Signing secret, canonical string and `x-client-token`/`x-tr-signature`
  formats are unchanged (vectors still pinned in `tests/core_tests.rs`).

### Session

- New visitor session: `POST /wefeed-mobile-bff/user-api/visitor-login`
  (JWT expiry honoured, `uid` captured), `x-user` absorption on every
  response, and one automatic refresh after a 401/403. The 0.1.x
  ranking-list bootstrap (`tokenUrl` + `x-user`) remains the fallback.
- Legacy mode (`{"identityMode":"legacy"}`) keeps the pre-0.2.0 header set,
  single-host transport, ranking-list token and empty-signature caption
  quirk byte-for-byte.

### Transport

- Mobile BFF host pool with failover: `api6/api5/api4/api4sg/api3/api6sg
  .aoneroom.com` + `api.inmoviebox.com`, rotating start index, retryable
  statuses (406/407/429/5xx) with `Retry-After` backoff, redirect detection
  and a 16 MiB response cap. Configured via `mobileHosts`; a 0.1.x
  `mobileBase` override still pins a single host.

### New raw endpoints (`MovieBoxClient`)

- `play_info_v2(subjectId, se, ep)` — play manifest (`data.streams[]`).
- `episode_resources(subjectId, se, ep)` — episode-scoped `resource/v2`
  listing.
- `resource_page(subjectId, se, ep, resolution, page)` — paginated
  `resource` listing.
- `resource_position(subjectId, resourceId, failUrl)` — placeholder-clip
  recovery.
- `ext_captions(subjectId, resourceId)` — external subtitles for a resource.
- `home_page(tabId, page)` — raw `tab-operating` for any tab/page.

### Streams fallback

- `streams()` now falls back to the mobile `play-info/v2` manifest when the
  h5 play call yields nothing (the upstream answers `403 PLAY_V2_REQUIRED`
  there for part of the catalog). Fallback links carry the CDN headers the
  standalone client sends (`Referer: https://sportslive.wine`, app UA,
  cleaned `signCookie`), and placeholder/deprecation clips are skipped.

### Misc

- Version bumped to 0.2.0; `tokio` gains the `time` feature (failover
  backoff). FFI surface unchanged — the C header and Dart bindings stay
  valid.

## Unreleased

### Documentation

- Full professional English documentation suite:
  - README rewritten end-to-end (quick start, Flutter/C integration,
    configuration, maintenance runbook, versioning policy).
  - `docs/ARCHITECTURE.md` — design goals, system context, module map,
    Dart → Rust provenance, runtime state model, data flows, deliberate
    deviations from the Dart client.
  - `docs/MOVIEBOX_PROTOCOL.md` — complete wire-protocol specification:
    signing (with worked examples), token lifecycle, endpoint catalog,
    home/detail/stream/subtitle algorithms, adult heuristic, maintenance
    runbook.
  - `docs/API_REFERENCE.md` — every public type, function and FFI symbol.
  - `docs/INTEGRATION.md` — Flutter/Dart, C and Rust integration guides,
    build matrix (desktop/Android/iOS), threading and update strategy.
- Add `CONTRIBUTING.md` (style rules, layering table, testing expectations,
  PR checklist).
- Add MIT `LICENSE`.

## 0.1.0 — first extraction

Core extracted from the SparkBox Flutter app (RMB `flutter` @ `1d675b8`) into Rust.

- `MovieBoxClient` facade: `home`, `suggest`, `search_rich`, `detail_rich`,
  `play_detail`, `seasons`, `streams` (+ subtitles), `type_label`.
- Mobile BFF client with 1:1 request signing (`x-client-token`, `x-tr-signature`
  HMAC-MD5 over the canonical string, `x-client-info`), guest-token caching and
  the v4→v3 detail retry.
- Web (h5) client with token bootstrap/refresh and the region-independent
  home/trending/suggest/search/detail/play endpoints.
- Stream resolution across dub variants (movies try se/ep 0/0 then 1/1),
  dash/hls/mp4 links with per-link player headers, mobile caption endpoints for
  external subtitles, "Original first, then quality desc" ordering.
- Adult-content heuristic ported bug-for-bug, switchable at runtime.
- `Config` with runtime JSON override for hosts, user agents, signing key and
  client-info blobs.
- C-ABI FFI crate (`sparkbox-ffi`, cdylib/staticlib) with a JSON envelope;
  C header + Flutter/Dart binding helper under `bindings/`.
- 32 tests, including independently derived signing regression vectors.
