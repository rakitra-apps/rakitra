# Deploy pertama

Asumsinya server sudah [terpasang](instalasi.md) dan Anda sudah `rakitra login`.

## 1. Buat proyek, environment, dan app

```sh
rakitra project create toko
rakitra environment create toko production
rakitra app create web -p toko -e production --memory 256M
```

`--memory` dan `--cpu` (persen satu core) opsional.

## 2. Tentukan sumber

Dari repository Git:

```sh
rakitra git set web https://github.com/anda/toko.git --branch main
rakitra git token set web      # hanya untuk repository privat; token tidak ditampilkan
rakitra deploy web
```

Atau dari direktori di komputer Anda (paling besar 512 MiB setelah dikemas, `.git` tidak ikut):

```sh
rakitra deploy web --dir .
```

Tipe proyek (Node, Go, binary, static) dideteksi otomatis. Untuk mengaturnya sendiri, taruh `rakitra.toml` di akar sumber ([ADR 0013](../adr/0013-rakitra-toml.md)):

```toml
[app]
build = "node"
start = "node dist/server.js"

[healthcheck]
path = "/health"
```

App harus mendengarkan di port dari variabel lingkungan `PORT`. Deploy tidak memindahkan traffic ke rilis baru sebelum rilis itu sehat.

## 3. Pantau

```sh
rakitra deployment list web
rakitra deployment show <id>
rakitra logs web -f
```

## 4. Variabel lingkungan dan secret

```sh
rakitra env set web DATABASE_URL           # nilai diminta tanpa gema
rakitra env set web LOG_LEVEL=info
rakitra env set web TLS_KEY --from-file key.pem
rakitra env list web
rakitra deploy web                         # berlaku pada deploy berikutnya
```

Jangan taruh secret di argumen perintah: argumen terlihat di riwayat shell dan daftar proses.

## 5. Domain dan HTTPS

Arahkan DNS domain ke server, lalu:

```sh
rakitra domain add web toko.example.com
rakitra domain list web
```

Sertifikat diterbitkan otomatis. Untuk domain wildcard (`*.example.com`), tambahkan dulu penyedia DNS:

```sh
rakitra dns add cf --kind cloudflare     # kredensial diminta tanpa gema
rakitra domain add web '*.example.com'
```

## 6. Deploy otomatis dan rollback

```sh
rakitra git webhook create web       # secret hanya ditampilkan sekali
rakitra release list web
rakitra rollback web                 # ke rilis sebelumnya yang pernah live
```
