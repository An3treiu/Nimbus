# Security Policy

Nimbus is a privacy-first, self-hosted cloud drive. Security is the product, not
a feature — this document describes the threat model, what Nimbus actually
protects (and what it doesn't yet), how to deploy it safely, and how to report a
vulnerability.

## Reporting a vulnerability

**Please do not open a public issue for security problems.**

- Use GitHub's **[Report a vulnerability](https://github.com/An3treiu/Nimbus/security/advisories/new)**
  (Security → Advisories) to open a private report, or email the maintainer.
- Include a description, affected version/commit, and a reproduction if possible.
- We aim to acknowledge within 72 hours and to ship a fix or mitigation for
  confirmed high/critical issues as quickly as practical, crediting you unless
  you prefer to remain anonymous.

## Threat model

**What Nimbus defends against**

| Adversary | Guarantee |
|---|---|
| Honest-but-curious GitHub / storage backend | With encryption on, GitHub only ever stores ciphertext. File bytes are AES-256-GCM sealed client-side; the path is bound as AES-GCM associated data, so ciphertext can't be silently moved between paths. |
| Passive network attacker | All production traffic is expected to run behind a TLS reverse proxy (Caddy). Session and token cookies are `Secure`, `HttpOnly` (session), `SameSite=Strict`. |
| Anonymous internet caller | A non-loopback bind refuses to start without `NIMBUS_ADMIN_TOKEN`. The API fails **closed**; open (no-credential) mode is loopback-only by default and public self-registration of the first admin is disabled unless explicitly opted in. |
| Loss of the local `/data` cache | The wrapped data key is backed up to the repo (`.nimbus/vault.json`) and restored on startup, so a lost cache doesn't destroy an encrypted drive. Large-file chunks are committed as real git tree entries, so GitHub GC can't prune them. |
| XSS / malicious file content | A strict Content-Security-Policy (`script-src 'self'`), `X-Content-Type-Options: nosniff`, and forced `Content-Disposition: attachment` for scriptable file types (HTML/XML/SVG) limit script execution in the app origin. |

**What Nimbus does _not_ (yet) fully defend against — see [Known limitations](#known-limitations)**

- **Multi-tenant isolation.** All accounts on one instance currently share a
  single drive and a single encryption key. Treat multi-user mode as "several
  trusted people sharing one drive", not as mutually-distrusting tenants.
- **A fully malicious storage backend reordering chunks.** Per-chunk ciphertext
  is authenticated and path-bound, but the chunk manifest itself is not yet
  order-authenticated end-to-end.
- **Brute-force at scale.** There is no built-in rate limiting yet (put it at the
  reverse proxy — see below).
- **Zero-knowledge _sharing_.** A shared file is decrypted server-side before
  being served. Only share from an instance you trust.

## What's implemented

**Encryption (zero-knowledge, opt-in via `NIMBUS_ENCRYPTION_PASSPHRASE`)**

- AES-256-GCM envelope encryption. A random 256-bit data key (DEK) encrypts
  files; the DEK is wrapped by an Argon2id-derived key (your passphrase) and,
  independently, by a one-time recovery key. Either unwraps the DEK.
- Each file's path is bound as AES-GCM associated data.
- The plaintext and DEK never leave the process; GitHub only sees ciphertext.
- The **wrapped** DEK (never the passphrase or recovery key) is backed up to the
  repo so the drive survives loss of `/data`.

**Authentication & access control**

- Passwords hashed with Argon2id (per-user salt). Argon2id runs off the async
  runtime (`spawn_blocking`) to prevent CPU-exhaustion DoS.
- Login timing is equalized on the missing-user path (no username enumeration).
- Server-side sessions in an `HttpOnly; Secure; SameSite=Strict` cookie.
- Admin/share-password comparisons are constant-time.
- The API fails closed on database errors; open mode requires no admin token,
  an explicit opt-in, **and** zero existing accounts.

**Transport & browser hardening**

- Security headers on every response: `Content-Security-Policy`,
  `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`,
  `X-Frame-Options: DENY`, `Cross-Origin-Opener-Policy`, `Permissions-Policy`.
- Downloads carry a correct `Content-Type`; scriptable types are forced to
  download rather than render inline.
- Share passwords travel in the `X-Share-Password` header, never in the URL.

**Data integrity**

- Uploads over the chunk threshold are split, and every chunk is committed as a
  durable git tree entry (deduped by content SHA).
- Uploads to Nimbus-managed prefixes (`.nimbus/`, `.nimbus-chunks/`,
  `.nimbus-trash/`) are rejected (no quota bypass / hidden files).
- `LIKE` queries escape wildcards and use `strip_prefix`, so crafted folder
  names can't over-match or panic the handler.

## Deployment hardening guide

1. **TLS is mandatory in production.** Run behind Caddy/nginx/Traefik. Never
   expose `:8080` directly. `Secure` cookies require HTTPS (browsers accept them
   on `http://localhost` for local dev).
2. **Set `NIMBUS_ADMIN_TOKEN`** (`openssl rand -hex 32`) for any networked
   instance. Nimbus refuses to bind a public address without it.
3. **Enable encryption** (`NIMBUS_ENCRYPTION_PASSPHRASE`) and store the printed
   recovery key offline. Losing both the passphrase and recovery key is
   unrecoverable — that is the point of zero-knowledge.
4. **Provide a GitHub PAT** (`NIMBUS_GITHUB_TOKEN`) if you want the vault backup
   to auto-restore after a `/data` loss.
5. **Rate limiting:** until it's built in, add it at the proxy. Example (Caddy):
   ```
   @auth path /api/auth/* /s/*
   rate_limit @auth { zone auth events 20 window 1m }
   ```
6. **Least-privilege container:** the provided `docker-compose.yml` runs Nimbus
   as a non-root user with `no-new-privileges`, a read-only root filesystem, and
   `/data` as the only writable volume.
7. **Back up `/data`** anyway (it holds sessions, the encrypted OAuth token, and
   the local recovery-key file if you wrote one).

## Known limitations (security roadmap)

Tracked, honest, and prioritized:

- [ ] Real per-user / per-team authorization before advertising "multi-user".
- [ ] Built-in IP-keyed rate limiting + per-account login lockout.
- [ ] Order-authenticated chunk manifests (bind chunk index + count + file hash).
- [ ] Hash session tokens at rest; idle + absolute expiry; revoke-all.
- [ ] Zeroize key material in memory (`zeroize`); pinned Argon2id parameters.
- [ ] Stream large downloads to bound server memory.
- [ ] Exchange the admin token for an `HttpOnly` session (remove JS-readable cookie).
- [ ] `CatchPanicLayer` + request/upstream timeouts.
- [ ] Supply-chain: `cargo-deny`/`cargo-audit` gate, SHA-pinned Actions, SBOM.

## Supported versions

Nimbus is pre-1.0; security fixes land on `main`. Run the latest release.
