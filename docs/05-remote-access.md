# 05 · Akses remote

Tiga cara, dengan identitas & RBAC yang sama:

| Mode | Cara kerja | Port publik yang dibutuhkan |
|---|---|---|
| **HTTPS** | CLI/TUI/Web bicara ke API lewat domain panel. CLI login via OAuth device flow (buka browser → SSO/passkey → token terikat device) | TCP 443 |
| **SSH tunnel** | `rakitra remote add prod --ssh user@host`. CLI membuka SSH (key-based) dan meneruskan ke `api.sock`. API tidak perlu diekspos sama sekali | SSH (bisa via WG) |
| **WireGuard** | `rakitra-vpn up` → login di browser (SSO/passkey/MFA) → server membuat peer **ephemeral** (TTL mis. 12 jam) → panel & SSH bisa diakses lewat IP privat | UDP 443 |

Mode HTTPS hanya tersedia bila panel dalam mode **public**. Di mode **private**, CLI memakai SSH tunnel atau WireGuard ([04-security](04-security.md#mode-panel-public--private)).

## SSH tunnel

- Memakai SSH yang sudah ada di server, dengan autentikasi public key.
- CLI menjalankan `ssh <host> rakitra bridge` yang meneruskan stdin/stdout ke `api.sock`. Tidak ada port forwarding TCP, jadi tidak ada port lokal yang bisa diakses proses lain.
- User SSH harus anggota grup `rakitra-cli`. Setelah tersambung, tetap wajib login Rakitra (identitas SSH saja tidak cukup).

## rakitra-vpn

- Server: interface `wg-rakitra` dikelola `rakitra-helper` (kernel WireGuard via netlink; fallback userspace `boringtun`).
- Client: kunci privat dibuat di device dan tidak pernah dikirim. Yang dikirim hanya public key yang ditandatangani sesi login.
- Peer otomatis dicabut saat TTL habis, user dinonaktifkan, atau sesi di-revoke.
- Policy berbasis identitas: IP VPN dipetakan ke user, sehingga proxy/firewall tahu *siapa* yang mengakses dan bisa membatasi per role (mis. `viewer` hanya ke panel, `admin` ke panel + SSH).
- Platform client: Linux & macOS dulu, Windows menyusul.
