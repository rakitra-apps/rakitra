# 03 · rakitra-proxy

Bukan pengganti Traefik secara umum. Cakupannya hanya yang dipakai platform sekelas Dokploy, dan bisa dikonfigurasi langsung dari `rakitrad` tanpa label Docker atau file YAML.

## Routing & trafik

- Routing berdasarkan host + path prefix (opsional strip prefix)
- Redirect HTTP→HTTPS, www↔non-www
- HTTP/1.1, HTTP/2, WebSocket
- Load balancing (round robin) ke beberapa replika + health check
- Serve static file langsung (dengan precompressed gzip/brotli)
- Security headers default (HSTS, X-Content-Type-Options, dll.), custom headers
- Basic auth, IP allow/deny list, rate limit per IP, batas ukuran body
- Halaman maintenance & error
- Access log terstruktur (JSON) yang bisa dibaca dari UI

## ACME & sertifikat

- HTTPS otomatis via ACME (Let's Encrypt/ZeroSSL): HTTP-01, TLS-ALPN-01, dan **DNS-01** (wildcard & domain yang belum mengarah ke server)
- Provider DNS-01 di MVP, lewat trait `DnsProvider` (crate `rakitra-dns`): Cloudflare, AWS Route 53, DigitalOcean, Hetzner, Google Cloud DNS, Vultr, Linode/Akamai, deSEC
- Fallback universal: **RFC 2136** (BIND/PowerDNS/Knot) dan **acme-dns** (CNAME delegation), jadi registrar tanpa API tetap bisa dipakai
- Kredensial provider disimpan terenkripsi dan dibatasi scope-nya (mis. token Cloudflare hanya `Zone:DNS:Edit` untuk zona tsb)
- Perpanjangan otomatis 30 hari sebelum kedaluwarsa, dengan backoff saat kena rate limit. Status sertifikat & kegagalan tampil di UI dan memicu notifikasi.

## Fitur keamanan tambahan (pembeda)

- **Forward auth bawaan**: aplikasi apa pun bisa dilindungi login Rakitra (SSO/MFA) dengan satu toggle, cocok untuk tool internal.
- **Scanner guard**: blok otomatis pola scan umum (`/.env`, `/wp-admin` di app non-WordPress, `/.git`) + ban sementara (mirip fail2ban, tapi di proxy).
- Panel admin bisa di-bind **hanya** ke interface WireGuard.
- Perlindungan terhadap request smuggling (`Content-Length` vs `Transfer-Encoding`), header ganda yang ambigu, header terlalu besar, dan slowloris (timeout header/body).

## Stack

`tokio` + `hyper` + `rustls` (tanpa OpenSSL) + `instant-acme`. Pingora layak dipertimbangkan nanti kalau butuh fitur lebih berat, tapi untuk target 512 MB, hyper langsung lebih ringan dan lebih terkendali.

Map yang key-nya berasal dari request (host, header, IP) **wajib** memakai hasher yang tahan DoS (default `SipHash`).
