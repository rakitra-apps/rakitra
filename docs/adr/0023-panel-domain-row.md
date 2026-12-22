# 0023 · Domain panel sebagai baris `domains` tanpa app

- **Status**: Diterima
- **Tanggal**: 2026-12-22
- **Pengusul**: Claude Code
- **Disetujui oleh**: owner, 2026-12-22 (`app_id` boleh kosong)
- **Memperbarui**: [ADR 0022](0022-panel-mode.md) (tempat menyimpan domain panel) dan [ADR 0019](0019-acme.md) (sertifikat domain panel)

## Konteks

[ADR 0022](0022-panel-mode.md) menetapkan satu domain panel dengan sertifikat ACME, dan domain itu tidak boleh sama dengan domain app mana pun. Skema sampai migrasi 0019 mengikat setiap baris `domains` ke sebuah app (`app_id NOT NULL`), dan `certificates`, `certificate_attempts`, serta `acme_orders` mengacu ke `domains.id`.

## Pilihan yang dipertimbangkan

1. **Baris `domains` dengan `app_id` kosong.** Sertifikat, jadwal ACME, batas jumlah domain, dan keunikan host memakai kode yang sama. Risikonya: kode yang mengira setiap domain punya app.
2. **Tabel terpisah untuk domain panel.** Tidak ada `NULL` di `domains`, tetapi keunikan host lintas dua tabel harus dijaga sendiri, dan ACME serta tabel sertifikat harus mengenal dua jenis acuan.
3. **Setting `panel.domain` tanpa baris.** Sertifikat tidak punya tempat yang berkunci ke host.

## Keputusan

Pilihan 1.

- Migrasi 0020 membangun ulang `domains` dengan `app_id` yang boleh kosong. Semua baris, redirect, dan percobaan sertifikat yang ada tetap. Pembangunan ulang berjalan dengan `foreign_keys` mati di luar transaksi, dan `PRAGMA foreign_key_check` dijalankan sebelum commit: bila ada kunci yang rusak, tidak ada yang berubah.
- `CHECK (app_id IS NOT NULL OR (wildcard = 0 AND redirect_to IS NULL))`: domain panel adalah host persis dan tidak mengalihkan.
- Indeks unik `domains_one_panel ON domains ((1)) WHERE app_id IS NULL`: paling banyak satu domain panel.
- Domain panel menghitung terhadap `MAX_DOMAINS`, dan keunikan `(host, wildcard)` melarang app memakai host yang sama, dan sebaliknya.
- Mengganti domain panel menghapus baris lama beserta sertifikatnya, dalam satu transaksi dengan entri audit `panel.domain`. Menetapkan domain yang sama tidak mengubah baris maupun sertifikatnya, tetapi tetap tercatat di audit.
- Jalur domain app (`GET`/`DELETE /v1/domains/{id}`, perpanjangan, daftar domain app) menjawab `404` untuk baris panel. Domain panel hanya lewat `/v1/panel/domain` dan `rakitra panel domain`.
- Domain panel hanya bisa diubah selama mode private (`409 panel_is_public`), dan perubahannya butuh mode sudo. Tidak ada jalur darurat root untuk ini.
- Route dan sertifikat panel hanya dikirim ke proxy selama mode public. Sertifikatnya tetap diterbitkan selama private, seperti di ADR 0022.

## Konsekuensi

- Skema naik ke 20 dan protokol IPC ke 12 (upstream `panel`).
- `Domain.app_id` bertipe `Option<AppId>`. Kode yang membaca domain per app tidak pernah melihat baris panel, karena semua query-nya memfilter `app_id`.
