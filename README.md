# Model Bridge

[![Release](https://img.shields.io/github/v/release/niuji/model-bridge?style=flat)](https://github.com/niuji/model-bridge/releases)
[![CI](https://github.com/niuji/model-bridge/actions/workflows/release.yml/badge.svg)](https://github.com/niuji/model-bridge/actions/workflows/release.yml)
[![Rust](https://img.shields.io/badge/built%20with-Rust-dea584?style=flat)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/github/license/niuji/model-bridge?style=flat)](LICENSE)

A self-hosted model gateway with two proxies. The **LLM proxy** routes OpenAI Chat, OpenAI Responses, and Anthropic requests. The **System One proxy** routes structured decision requests to System One-compatible providers. The admin UI provides provider configuration, API keys, model discovery, and usage for each proxy.

- **Model-based routing.** Model Bridge looks up the requested model within its protocol channel and forwards the request using the configured upstream credentials.
- **Self-contained binary.** The Vue admin UI and the builtin provider list are embedded at compile time — download one file and run.
- **Client key management.** Issue `mb-...` gateway keys, hashed (SHA-256) for auth, optionally encrypted (AES-256-GCM) at rest.
- **Usage & cost visibility.** Per-model token counts (incl. cache read/write), request logs, daily/hourly charts in the dashboard.
- **LLM SSE streaming** with cross-chunk usage extraction.
- **Case-insensitive model routing** — clients can send any case; the canonical id is forwarded upstream.
- **Hardened defaults.** Loopback-bound admin API, disabled HTTP redirects (SSRF), `http(s)`-only upstream base URLs, 64 MiB body limit, SQLite WAL.

## How it works

| Proxy | Client endpoints on port 10010 |
| --- | --- |
| LLM | `/openai-chat/v1/*`, `/openai-responses/v1/*`, `/anthropic/v1/*` |
| System One | `POST /system-one/v1/systemone`, `GET /system-one/v1/models` |

The admin server runs on loopback port `10020` by default. Each protocol channel has its own model route table. Existing client keys are scoped to LLM. Issue a key from the System One section to call decision endpoints.

Both OpenAI `/v1/models` endpoints include the configured display `name` and report `context_length` and `top_provider.max_completion_tokens` when known. The Anthropic endpoint reports `max_input_tokens` and `max_tokens`. Sync in the provider editor pre-fills limits for new models. For existing models, sync shows missing limits and changes to saved values. Each changed limit requires explicit selection. Edit or clear either value and save to publish it. Background probes never overwrite the saved values.

## Quick start

### 1. Run the binary

Download the latest archive from [Releases](https://github.com/niuji/model-bridge/releases) — `model-bridge-linux-amd64.tar.gz` or `model-bridge-windows-amd64.zip` — extract, and run:

```bash
# Linux
tar -xzf model-bridge-linux-amd64.tar.gz
./model-bridge

# Windows: extract the zip, then double-click model-bridge.exe
```

No config file required — it starts with sensible defaults. To set an encryption key (recommended), copy the bundled template:

```bash
cp model-bridge.toml.example model-bridge.toml
# then set encryption_key to the output of:  openssl rand -base64 32
```

Logs confirm startup:

```
INFO  proxy service starting on 127.0.0.1:10010
INFO  admin service starting on 127.0.0.1:10020
```

### Linux user service and browser updates

On Linux x86_64 with `systemd --user`, install the binary and both service units once:

```bash
bash scripts/install-user.sh --binary /path/to/model-bridge
# Or build this checkout, then install:
bash scripts/install-user.sh --build
```

Existing installations must rerun the updated installer with a binary that supports browser updates. This bootstrap registers the installation and installs the independent `model-bridge-update.service`; it is started only when an update is requested. Configuration and existing data are preserved. The installer refuses to replace a binary while an update is running or its journal needs recovery.

Click the version in the admin sidebar to check releases and choose **更新并重启**. The backend checks stable releases daily; it never installs one without your request. Browser updates support only installer-managed Linux x86_64 user services. Other installations, including Windows, containers, and system-wide units, require a manual upgrade.

Use **更新代理** in the update dialog to save an HTTP/HTTPS proxy URL (for example, `http://127.0.0.1:7890`, using your proxy's HTTP or mixed port). Saving a non-empty proxy first tests access to the GitHub release page (8-second timeout); a failed test leaves the previous configuration unchanged. Clearing the proxy skips this test. The main service and update worker read the shared `~/.local/share/model-bridge/update/proxy.json` configuration before each check or download, without requiring a service restart. Blank means direct access, ignoring proxy environment variables; a configured proxy failure is reported without falling back to direct access. This setting affects only software updates, and does not change a download already in progress.

The updater verifies the release manifest, archive size, and SHA-256 checksum before stopping the service. Existing proxy requests get up to 120 seconds to finish. It backs up the binary and SQLite database, then validates the replacement before admitting traffic. Failures before commit restore the previous binary and database; after commit, automatic rollback is disabled to preserve new writes. The UI reconnects during restart and refreshes after success.

If interrupted, run these commands as the user who installed the service:

```bash
systemctl --user start model-bridge-update
journalctl --user -u model-bridge-update -n 100
```

Do not delete `~/.local/share/model-bridge/update` to bypass recovery. The journal and backups record which version and database can safely run. The user service runs while your user manager is active; the installer does not enable linger.

### 2. Configure a provider

Open the admin UI at **http://127.0.0.1:10020** → **Providers**:

1. Pick a provider (e.g. DeepSeek), toggle it **enabled**.
2. Paste your **upstream API key** (the one the provider issued you).
3. Click **fetch models** to pull the model list from the upstream `/v1/models`, or add models manually.
4. Save.

### 3. Issue a client key

**API Keys** → **Create** → copy the `mb-...` key (shown once).

### 4. Call it

Point any OpenAI/Anthropic-compatible client at the proxy using your `mb-` key:

```bash
# OpenAI protocol
curl http://localhost:10010/openai-chat/v1/chat/completions \
  -H "Authorization: Bearer mb-xxxxxxxx-..." \
  -H "Content-Type: application/json" \
  -d '{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}'
```

```bash
# Anthropic protocol
curl http://localhost:10010/anthropic/v1/messages \
  -H "x-api-key: mb-xxxxxxxx-..." \
  -H "anthropic-version: 2023-06-01" \
  -H "Content-Type: application/json" \
  -d '{"model":"claude-sonnet-4-6","max_tokens":256,"messages":[{"role":"user","content":"hi"}]}'
```

Or from the SDKs:

```python
from openai import OpenAI
client = OpenAI(base_url="http://localhost:10010/openai-chat/v1", api_key="mb-...")
```

```python
from anthropic import Anthropic
client = Anthropic(base_url="http://localhost:10010/anthropic", api_key="mb-...")
```

The `mb-` key is accepted as either `Authorization: Bearer` or `x-api-key`; Model Bridge rewrites the request with the correct upstream auth header (Bearer for OpenAI-style, `x-api-key` for Anthropic-style) and rewrites the body's `model` to the canonical case stored for that route.

### Call System One

1. Select **System One → 供应商** in the admin UI. Enter an upstream API key, enable the provider and channel, and select a model.
2. For the hosted System One service, fetch models from the upstream catalog. For Alibaba Cloud Model Studio, enter the workspace ID and add `decision-model-preview`. The built-in provider uses Beijing. For Volcano Ark, add `doubao-seed-2-1-lite-260915` or your inference endpoint ID. The gateway sends Ark's required beta header.
3. Create a gateway key in **System One → API 密钥**. Use it to call `GET /system-one/v1/models` and copy the model's `name`.

```bash
curl http://localhost:10010/system-one/v1/systemone \
  -H "Authorization: Bearer $SYSTEM_ONE_API_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"decision-model-preview","state":"I was charged twice","questions":{"duplicate":{"type":"noul","instructions":"Did the customer report a duplicate charge?"}}}'
```

Read the result at `answers.duplicate`. The upstream determines available question types, input limits, and output fields. For a custom provider, use channel type `system_one` and set `base_url` to the upstream version prefix before `/systemone`.

### User-defined System One providers with Peta

The native Rust adapter needs network access to Peta and its model gateway. Use the trusted querykey URL and tokens for your environment. When migrating from the Python SDK, supply the authentication URL and both tokens previously supplied by the SDK. Add an entry to the array in the service account’s `~/.mb/providers.json`. Restrict file access to that account. The optional icon accepts a PNG data URL, HTTPS URL or existing icon filename.

```json
[
  {
    "id": "example",
    "name": "Example",
    "access_type": "file",
    "adapter": "peta",
    "channels": [{ "type": "system_one", "base_url": "/v1" }],
    "models": { "<upstream-model-id>": "<display-name>" },
    "app_id": "<your-app-id>",
    "kid": "<your-kid>",
    "auth_url": "https://auth.example.com/api-key/querykey",
    "peta_token": "<your-peta-token>",
    "herald_token": "<your-herald-token>"
  }
]
```

Restart the gateway after editing the file. All valid System One gateway keys share this provider’s upstream credentials. If any authentication field is missing or blank, the provider remains visible in the admin UI, but its models are unavailable and calls return HTTP 404. Each provider caches its Bearer key, endpoint and authentication metadata in memory for 30 minutes. Concurrent calls share one refresh. A model response of HTTP 401 or 403 invalidates that key and triggers one retry. Credential exchange failures return HTTP 502. Restarting clears the cache.

## Configuration

`model-bridge.toml` is optional; defaults are shown below. See [`model-bridge.toml.example`](model-bridge.toml.example) for a commented template.

| Field | Default | Description |
|---|---|---|
| `proxy.host` / `proxy.port` | `127.0.0.1` / `10010` | Proxy listen address. Set to `0.0.0.0` to make it reachable on your LAN (a valid `mb-` key is still required). |
| `admin.host` / `admin.port` | `127.0.0.1` / `10020` | Admin listen address. **Keep loopback** — the admin API has no app-level auth. |
| `database.path` | `model-bridge.db` | SQLite database path. |
| `database.encryption_key` | `""` | base64 of 32 bytes; encrypts client `mb-` keys at rest (AES-256-GCM). Empty = plaintext (only safe while admin is loopback). Generate with `openssl rand -base64 32`. |
| `bridge.refresh_interval_min` | `10` | How often the route table and API-key cache refresh. |
| `providers_file` | `providers.json` | Provider definitions file. If missing on disk, the embedded builtin set is used. |

### Client key encryption

Without `encryption_key`, client `mb-` keys are stored in plaintext (acceptable only while the admin server is loopback-bound). Set it to seal keys with AES-256-GCM. Decryption falls back to the raw value for legacy rows, so enabling it needs no migration; **rotating** the key invalidates previously-sealed keys (re-issue them via the UI). Proxy auth uses a SHA-256 hash, not the encrypted column, so auth is unaffected.

## Providers

Providers are defined in three layers, merged at startup:

1. **Builtin `providers.json`** — id, name, channels, models endpoint. Embedded in the binary. Ships with **OpenAI, DeepSeek, Kimi, MiniMax, 小米 MiMo (Xiaomi MiMo), 智谱 (BigModel), SiliconFlow, OpenRouter, 火山方舟 (Volcengine Ark)** — `providers.json` is the source of truth for this list.
2. **`~/.mb/providers.json`** — same schema; a matching `id` overrides the builtin, a new `id` is appended. Use this for private or corporate providers without forking the repo.
3. **SQLite** (runtime overrides, via the admin UI) — upstream API key, enabled state, per-channel base URL, model whitelist.

Model Bridge skips individual entries with invalid IDs or field types and keeps the last valid definition for that ID. If the file cannot be read or parsed as a JSON array, only builtin providers load.

Set the optional `console_url` field to an HTTP(S) URL to show a console link on the provider card. For example, `[{"id":"deepseek","console_url":"https://platform.deepseek.com/"}]` in `~/.mb/providers.json` overrides the builtin link; `"console_url": null` hides it.

For API key providers, set `channels[].headers` to send the same custom headers to the channel's inference `base_url` and, when configured, its `models_endpoint` for manual and scheduled discovery. Header names are case-insensitive and values must be strings. Configured headers take precedence over matching client headers. The gateway manages authentication and connection headers. The builtin Volcano Ark System One channel uses `"headers": {"ark-beta-systemone-api": "true"}`. Use this form in any local override that used `system_one_beta`.

A provider can declare multiple **channels** of different protocol types (`openai_chat`, `openai_responses`, `anthropic`). A model is bound to **one** channel — each entry in the model whitelist carries its `channel_type`, so serving the same model on two channels means adding it to each one separately. Non-`claude`/`anthropic` models reachable via an Anthropic channel are also exposed with a `claude-` prefix, so Claude-Code-style clients can address them.

For an Anthropic API key that requires an explicit workspace, set `"headers": {"anthropic-workspace-id": "wrkspc_..."}` on the Anthropic channel in `~/.mb/providers.json` and restart Model Bridge. Move any previously saved inference workspace to this field, including workspace IDs passed to the model query API. Clients cannot select a workspace through a request header. Model discovery follows Anthropic's `has_more` / `last_id` pagination and only replaces the saved upstream snapshot after every page succeeds.

The backend retains optional **Cost API Key** support for credentials with Admin API permissions, but the provider dialog does not expose a cost-key input. Existing credentials are preserved when saving the form. This key is used only for cost queries, never inference, and is not returned by the configuration API. Without it, scheduled cost queries are skipped. Like upstream inference keys, it is stored in the local database, so protect that file.

The Anthropic card shows **month-to-date spending in USD (UTC), not remaining credit balance**. The cost adapter uses the Workspace ID saved in the provider dialog to limit the total to that workspace; an empty setting covers the entire organization. Reports include all usage in that scope, not just traffic through this gateway. The adapter follows Cost API pagination and converts amounts from cents to dollars. Refresh uses the existing balance refresh interval/button; failures retain the last successful amount, month, and timestamp. Changing the workspace or cost key clears the old snapshot. Reporting can lag, and Priority Tier costs are excluded by the upstream Cost API. See [Anthropic authentication](https://platform.claude.com/docs/en/manage-claude/authentication) and [Usage and Cost API](https://platform.claude.com/docs/en/manage-claude/usage-cost-api).

Xiaomi MiMo uses the **pay-as-you-go API** at `api.xiaomimimo.com`, with OpenAI Chat Completions, OpenAI Responses, and Anthropic Messages channels. Enter a pay-as-you-go API key in the provider dialog, sync and select models for each desired channel, then enable the provider. Token Plan keys use separate endpoints and do not work with this preset. See the [official setup guide](https://mimo.mi.com/docs/en-US/quick-start/summary/first-api-call). MiMo's Responses API does not support `previous_response_id`; clients must send conversation history with each request ([API reference](https://mimo.mi.com/docs/en-US/api/chat/responses)).

## Admin API

Served on the loopback admin server at `/api/admin/`:

| Method | Path | Purpose |
|---|---|---|
| GET | `/providers` | list merged providers |
| GET / PUT | `/providers/{id}` | get / update a provider (api_key, enabled, channels, models) |
| GET | `/providers/{id}/fetch-models?api_key=...&channel=anthropic` | probe upstream models using the configured channel headers |
| POST | `/providers/{id}/refresh` | force a full route table refresh |
| GET / POST | `/api-keys` | list / create client keys |
| GET / PUT / DELETE | `/api-keys/{id}` | reveal / toggle / delete a key |
| GET | `/logs` | request logs (paginated) |
| GET | `/stats/overview` · `/stats/models` · `/stats/daily` · `/stats/hourly` | usage statistics |

`/stats/models` returns separate rows for each provider, channel, and model over the last 30 days. The dashboard supports provider/channel filtering; historical records without a channel are shown separately.

With debug request logging enabled, OpenAI subscription HTTP errors also produce
`request-logs/<request_id>.response.json`, paired with `<request_id>.json`.
The response file contains the status, diagnostic response headers, and a redacted
error body (up to 64 KiB, with a 5-second read deadline); `truncated` and `read_error`
indicate incomplete capture. Incomplete or malformed JSON bodies are omitted to
avoid bypassing credential redaction, with `body_omitted` set to true.
These diagnostics are local files, separate from `/logs`.

## Build from source

Requires Rust (stable) and Node 20+.

```bash
# frontend — embedded into the binary at compile time via include_dir!
cd web && npm ci && npm run build && cd ..

# backend
cargo build --release      # → target/release/model-bridge
```

Rebuild the Rust binary after any frontend change so the updated `web/dist/` is embedded.

## Security notes

- **Admin API is unauthenticated.** It is bound to `127.0.0.1` by default. Do **not** set `admin.host` to a public address unless a trusted reverse proxy with auth sits in front — doing so logs a startup warning.
- **Client `mb-` keys** are SHA-256 hashed for proxy auth. The reveal copy is AES-256-GCM encrypted at rest when `encryption_key` is set.
- **Upstream provider keys** are stored in plaintext (used directly to forward requests). Protect the database file accordingly.
- **SSRF**: HTTP redirects are disabled and upstream base URLs are restricted to `http(s)`.
- **Body limit**: 64 MiB per request.

## Releases

Prebuilt static binaries are published for `x86_64-unknown-linux-musl` (no dynamic deps) and `x86_64-pc-windows-msvc`. Each archive bundles the binary plus `model-bridge.toml.example`. Pushing a `v*` tag triggers the release workflow; manual dispatch from the Actions tab runs the build only.

## License

Licensed under the [MIT License](LICENSE).
