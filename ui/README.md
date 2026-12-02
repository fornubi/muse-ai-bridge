# Muse Bridge UI

Dashboard untuk bridge muse.ai, dibangun di atas template chat Nuxt UI
([nuxt-ui-templates/chat](https://github.com/nuxt-ui-templates/chat), MIT).
Hanya frontend: tidak ada route server, database, auth, atau AI SDK di sini.
Semua data datang dari bridge Rust lewat `/api/*` dan `/v1/*`
(URL relatif, origin yang sama).

## Menjalankan (development)

```powershell
pnpm install
pnpm dev
```

Jalankan juga bridge-nya (`cargo run` di root repo) supaya proxy `/api`
dan `/v1` di `nuxt.config.ts` punya tujuan. Dashboard dev ada di
http://localhost:3000/ui/.

## Build (produksi)

```powershell
pnpm generate
```

Hasilnya ada di `.output/public/` dan disajikan oleh binary Rust di `/ui`
(lihat `src/server.rs`). Tidak butuh Node saat berjalan.

## Auth

Tidak ada halaman login. Kunci bridge (`BRIDGE_API_KEY`) dimasukkan di
sidebar dan disimpan di `localStorage`, lalu dikirim sebagai
`Authorization: Bearer <kunci>` di setiap request `/api` dan `/v1`.

## Halaman

- `/` — Chat baru (salam, prompt, project)
- `/chat/:project` — Chat dengan satu project (satu side chat muse.ai)
- `/status` — Status browser, uptime, request, antrean
- `/projects` — Peta project ke side chat & folder file
- `/logs` — Request chat terakhir
- `/config` — Selector CSS halaman muse.ai + probe
