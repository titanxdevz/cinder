# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `main` | Yes |
| Latest release | Yes |

## Reporting a Vulnerability

**Do not open a public GitHub issue for security vulnerabilities.**

Instead, report them privately using **GitHub Security Advisories**:
https://github.com/titanxdevz/cinder/security/advisories/new

Include:
- Affected component (auth, HTTP SSRF guard, WebSocket, voice/DAVE crypto, config loader, etc.)
- Steps to reproduce or a minimal proof of concept
- Impact and any suggested mitigation

You will receive an acknowledgment within **72 hours** and status updates as a fix is prepared.

## Security Notes for Operators

- Always set a strong, unique `server.password` (never leave the example password in production).
- Keep `sources.allow_private_http = false` unless you explicitly trust all callers (SSRF protection).
- Put Cinder behind TLS (Nginx / Caddy / Cloudflare) when exposed over the public internet.
- Run with a non-root user (the included `Dockerfile` does this by default).
