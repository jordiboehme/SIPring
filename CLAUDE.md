# CLAUDE.md - Project Context for AI Assistants

This file contains project context, decisions, and learnings for AI assistants working on SIPring.

## Project Overview

SIPring is a Docker-based SIP phone ringing service for triggering alerts (doorbell, notifications) via HTTP requests. It is written in Rust (Python until 0.3.11) and uses a custom SIP implementation inspired by [FemtoSIP](https://github.com/astoeckel/femtosip).

## Key Decisions

### SIP Protocol

1. **No SIP Authentication Needed**: The Gigaset N670 IP DECT base station accepts INVITE messages from LAN without authentication.

2. **CANCEL Requirements** (RFC 3261):
   - CANCEL must match INVITE exactly: Request-URI, Call-ID, From (with tag), To, Via (with branch)
   - Only the CSeq method changes from "INVITE" to "CANCEL"
   - Same CSeq number as the INVITE

3. **BYE Requirements**:
   - BYE requires the To-tag from the 200 OK response (dialog established)
   - Uses a new branch but same Call-ID
   - Incremented CSeq number

4. **Call State Machine**:
   ```
   IDLE → INVITING → RINGING → (timeout) → CANCELING → TERMINATED
                        ↓
                 (answered) → ANSWERED → (send BYE) → TERMINATED
   ```

5. **Caller ID Display**: Caller name and number (CLIP) come from the `From` header alone: display name = `caller_name`, user part = `caller_user` (e.g. `#107#1`), which the Gigaset matches against its phonebook for names and ringtones. Do NOT add `P-Asserted-Identity` or `Remote-Party-ID` headers: the N670 prefers them over `From`, cannot extract a number from their URI, and shows an empty CLIP (verified on hardware 2026-09-01). The INVITE is a single RFC-compliant header block (see `src/sip/messages.rs`); the original hardware capture file `invite_haustuer_clean.sip` no longer exists in the repo.

6. **Client-side robustness** (implemented 2026-09-01):
   - INVITE is retransmitted with a doubling interval until the first response (RFC 3261 Timer A style)
   - Non-2xx final responses (486, 487, 4xx) are ACKed so the peer stops retransmitting them
   - Received responses are filtered by Call-ID; stale packets from earlier dialogs are dropped
   - A 200 OK to INVITE arriving during CANCEL is handled with ACK + BYE (result: answered)

### Architecture

1. **Custom SIP vs Library**: Chose custom implementation over libraries like PJSIP because:
   - Minimal dependencies
   - Tailored to ring-only use case
   - Based on proven FemtoSIP concepts
   - Full control over SIP message format

2. **Rust with axum**: One static binary in a distroless image. `assets/openapi.json` is maintained by hand (it came from the Python version), a test checks that its endpoints exist. Error answers keep the format of FastAPI and Pydantic (`{"detail": ...}`), because clients may read them.

3. **JSON Storage**: Human-readable, NFS-compatible, simple backup. Every change holds `fcntl.flock` on a separate `<file>.lock` for the whole read-change-write cycle and replaces the file in one step, so several nodes can share one data directory. A damaged config file is never overwritten. The configurations stay in memory and are read again only when the file changes (inode, time, size). Keep the format readable for 0.3.11.

4. **Docker Networking**: Must use `network_mode: host` for SIP UDP to work correctly - SIP requires the source IP to match what the phone sees.

5. **Root in the container**: The image runs as root on purpose. Data directories of existing installations belong to root, a nonroot image could not save anymore.

6. **HEAD is refused**: axum answers HEAD like GET. A link preview must never ring the phone (`refuse_head` in `src/http.rs`).

7. **Shutdown**: Active rings get a CANCEL on SIGTERM, so no phone rings on after the container has stopped.

8. **Auth model**: When `SIPRING_USERNAME`/`SIPRING_PASSWORD` are set, the web UI and `/api/*` require basic auth (see `src/http/caller.rs`). The `/ring/*` and `/health` endpoints are intentionally unauthenticated so simple trigger devices can call them.

### Target Hardware

- **SIP Server**: Gigaset N670 IP DECT base station
- **Default Target**: `**610@192.168.1.100:5060`
- **Local Port**: 5062 (to avoid conflicts with other SIP software)

## Reference Files

- `src/sip/messages.rs` - canonical SIP message formats (INVITE/CANCEL/ACK/BYE)

## Testing Notes

`cargo test` runs everything against a fake phone (`tests/common/mod.rs`). Before a release that changes SIP code, test on the real N670.

### Expected Behavior
1. Phone should ring with "Klingel (Haustür)" displayed
2. After duration, ringing should stop (CANCEL sent)
3. If answered, BYE should be sent and call terminated

## API Endpoints

| Method | Path | Description |
|--------|------|-------------|
| GET | `/ring/{uuid-or-slug}` | Trigger ring |
| GET | `/ring/{uuid-or-slug}/cancel` | Cancel active ring |
| GET | `/ring/{uuid-or-slug}/status` | Check ring status |
| GET | `/api/configs` | List all configs |
| POST | `/api/configs` | Create config |
| GET | `/api/configs/{uuid}` | Get config |
| PUT | `/api/configs/{uuid}` | Update config |
| DELETE | `/api/configs/{uuid}` | Delete config |
| POST | `/api/configs/{uuid}/test` | Test ring (3s) |
| GET | `/api/active-rings` | Active ring states (for UI polling) |

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `SIPRING_DATA_DIR` | `/data` | Directory for config.json |
| `SIPRING_PORT` | `8080` | HTTP server port |
| `SIPRING_LOG_LEVEL` | `INFO` | Logging level |
| `SIPRING_USERNAME` | - | Basic auth username (optional) |
| `SIPRING_PASSWORD` | - | Basic auth password (optional) |
| `SIPRING_EVENT_RETENTION_DAYS` | `90` | Days to keep events (0 = forever) |

## User Preferences

1. **No AI Attribution in Commits**: Do not include "Co-Authored-By: Claude" or similar AI mentions in git commits.

2. **GitHub Releases for Version Changes**: When changing the version in `Cargo.toml`, write `release-notes/v<version>.md` in the same commit (format: `release-notes/README.md`), push the tag after CI is green and create the GitHub release from that file.

## Learnings

1. **SIP Message Format**: The INVITE was originally built with blank lines mid-headers to mirror a hardware capture; since 2026-09-01 it is a single RFC-compliant header block. Hardware verification on the N670 showed the old blank lines had been load-bearing by accident: they hid `P-Asserted-Identity`/`Remote-Party-ID` from the phone's parser. Once exposed as real headers, the phone preferred PAI over `From` and displayed an empty CLIP, breaking phonebook matching - so those headers were removed entirely (v0.3.10).

2. **Unicode in Slugs**: German umlauts (ü → u) need NFKD normalization for proper ASCII conversion.
