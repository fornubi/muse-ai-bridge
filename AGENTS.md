# AGENTS.md

# Standar Coding & Panduan Teknis Project MuseAIBridge

Project ini adalah **MuseAIBridge** — bridge lokal yang menyediakan API
kompatibel OpenAI (`POST /ai/chat/completions`) dan meneruskannya ke chat
muse.ai lewat browser yang sudah login (CDP). muse.ai tidak menyediakan API
key; bridge ini tidak memakainya. Bridge mengetik pesan ke halaman chat dan
mengembalikan balasannya. `BRIDGE_API_KEY` hanya melindungi server lokal ini.

Satu-satunya pengguna adalah pemilik mesin ini. Tidak ada multi-tenant,
tidak ada user login ke dashboard (selain kunci bridge di localStorage),
tidak ada tagihan. Jangan menambah fitur multi-tenant, role/permission,
atau SaaS ke proyek ini tanpa keputusan eksplisit user.

### Tech Stack Utama:

* **Backend:** Rust edition 2024 (cargo 1.85+), axum 0.8, tokio, rusqlite 0.37 (bundled, WAL), chromiumoxide 0.9, serde/serde_json, clap, thiserror
* **Browser:** MS Edge di PC ini (msedge.exe), headless secara default; `cargo run -- login` membuka jendela terlihat untuk login sekali
* **Frontend:** Nuxt 4.7 + Nuxt UI 4.13 (Vue 3 / TypeScript), Tailwind v4, pnpm; template chat nuxt-ui-templates/chat sebagai `ui/`
* **Database:** Satu file SQLite `bridge.db` di sebelah `.env` (akun, project, config non-secret, selector, log, riwayat chat)
* **Media:** balasan gambar muse.ai (blob URL) + upload gambar user; audio tidak bisa diekstrak, video tidak tersedia untuk akun/region ini

Ikuti arsitektur, konvensi, dan dependency yang sudah ada di project.
Jangan mengasumsikan library, file, atau arsitektur yang tidak benar-benar ada di project.

---

# Dokumen Acuan

Setiap pengembangan fitur **WAJIB** merujuk pada:

1. **`README.md`**: Sumber kebenaran proyek ini — cara setup, endpoint, storage, safety rules file tools, dan konfigurasi. Tidak ada PRD.md untuk MuseAIBridge: file `D:\Projects\Rust\PRD.md` adalah blueprint ERP yang tidak berhubungan dan BUKAN spesifikasi proyek ini.
2. **`src/db.rs`**: Skema SQLite (satu-satunya definisi tabel yang berlaku).
3. **`src/server.rs`**: Daftar route dan perilaku endpoint.
4. **`ui/`**: Pola halaman dan komponen Nuxt UI yang sudah ada.

Jika README.md dan kode bertentangan, tanyakan — jangan menebak diam-diam.

---

# 1. Prinsip Utama

Prioritas dalam menulis kode:

1. Keamanan & isolasi akun
2. Kebenaran kode
3. Arsitektur yang sudah ada
4. Konvensi framework
5. Type safety
6. Keterbacaan
7. Kemudahan pemeliharaan
8. Performa
9. Keringkasan kode

Kode harus:

```text
jelas
ringkas
eksplisit
type-safe
mudah dipelihara
```

Utamakan kode yang ringkas tanpa mengorbankan keterbacaan.
Jangan membuat kode menjadi panjang hanya karena ingin terlihat lebih eksplisit.

---

# 2. Aturan Penamaan

## 2.1 DILARANG Menggunakan Singkatan

Nama berikut TIDAK BOLEH disingkat:

* fungsi
* method
* variable
* parameter
* constant
* struct / enum
* field / property
* interface
* type
* composable
* component
* kolom database (DILARANG menyematkan singkatan satuan seperti `_ms`, `_gb`, `_mb`, `_sec`;
  gunakan nama bersih misal `duration_milliseconds` dan sertakan satuan pada komentar bila perlu)

Gunakan nama lengkap dan jelas.

### Jangan:

```rust
cfg
db
req
res
msg
idx
num
str
arr
obj
auth
repo
svc
util
acct
proj
```

### Gunakan:

```rust
configuration
database
request
response
message
index
number
string
array
object
authentication
repository
service
utility
account
project
```

```ts
// Jangan
const res = await fetch(...)
const msg = ...
const idx = ...
const err = new Error(...)

// Gunakan
const response = await fetch(...)
const message = ...
const index = ...
const error = new Error(...)
```

Aturan ini berlaku meskipun nama yang disingkat sudah umum digunakan.
Di kode, `configuration` ditulis lengkap, bukan `cfg`; `database` bukan `db`.

Pengecualian yang sah (bukan singkatan yang dilarang):

* `id` — istilah standar untuk identifier (dipakai di seluruh skema: `account_id`, `project_id`).
* `url` — istilah standar.
* `&str` / `String` — tipe bahasa Rust, bukan nama variable.
* `uuid` — format standar (`thread_uuid`).

---

# 3. Nama Fungsi

Nama fungsi harus menggunakan kata yang lengkap dan menjelaskan tujuannya.

### Jangan:

```rust
getUsr()
setPerm()
saveCfg()
delUsr()
updData()
execute()
```

### Gunakan:

```rust
getUser()
setPermission()
saveConfiguration()
deleteUser()
updateData()
execute_tool_call()
```

Jangan menggunakan nama fungsi ambigu:

```rust
doSomething()
handleData()
process()
run()
execute()
```

Gunakan nama yang spesifik:

```rust
createProject()
switchAccount()
openBrowser()
sendChatCompletion()
recordChatTurn()
```

---

# 4. Nama Variable

Nama variable harus lengkap dan mudah dipahami.

### Jangan:

```rust
let usr = ...;
let cfg = ...;
let db = ...;
let msg = ...;
```

### Gunakan:

```rust
let user = ...;
let configuration = ...;
let database = ...;
let message = ...;
```

Jangan menggunakan variable satu huruf jika masih bisa menggunakan nama yang jelas:

### Jangan:

```rust
for m in media { /* ... */ }
for i in 0..count { /* ... */ }
messages.iter().map(|m| m.role)
```

### Gunakan:

```rust
for media_item in media { /* ... */ }
for index in 0..count { /* ... */ }
messages.iter().map(|message| message.role)
```

---

# 5. Callback dan Closure

Aturan nama lengkap juga berlaku untuk callback:

### Jangan:

```ts
projects.map((p) => p.id)
messages.filter((m) => m.role === 'user')
items.sort((a, b) => a.name.localeCompare(b.name))
```

### Gunakan:

```ts
projects.map((project) => project.id)
messages.filter((message) => message.role === 'user')
items.sort((firstItem, secondItem) =>
    firstItem.name.localeCompare(secondItem.name),
)
```

Untuk index, gunakan `index` bukan `i`.

## 5.1 Penyederhanaan Callback & Direct Function Reference (Point-Free / Ringkas & Eksplisit)

DILARANG membuat wrapper arrow function atau closure anonim yang bertele-tele jika suatu fungsi dapat dipanggil langsung melalui referensi fungsinya (*direct function reference*).

### 1. Watchers di Vue (`watch`)

**Jangan:**

```ts
watch(isDark, () => {
    refreshStatus();
});
```

**Gunakan:**

```ts
watch(isDark, refreshStatus);
```

### 2. Event Listener di Template Vue (`@click`, `@submit`, `@change`)

**Jangan:**

```html
<UButton @click="() => refreshStatus()">
<UForm @submit="() => submit()">
```

**Gunakan:**

```html
<UButton @click="refreshStatus">
<UForm @submit="submit">
```

*(Gunakan arrow function inline hanya jika perlu mengoper argumen kustom khusus, misal `@click="removeAttachment(attachmentIndex)"`.)*

### 3. Async & Promises (`.then`, `.catch`, `.finally`)

**Jangan:**

```ts
fetchData()
    .then(() => { reloadProjects(); })
    .catch((error) => { handleError(error); })
    .finally(() => { stopLoading(); });
```

**Gunakan:**

```ts
fetchData()
    .then(reloadProjects)
    .catch(handleError)
    .finally(stopLoading);
```

### 4. Timers (`setTimeout`, `setInterval`)

**Jangan:**

```ts
setTimeout(() => {
    refreshStatus();
}, 500);
```

**Gunakan:**

```ts
setTimeout(refreshStatus, 500);
```

### 5. Array Filtering & Mapping Sederhana

**Jangan:**

```ts
items.filter((item) => Boolean(item));
values.map((value) => Number(value));
```

**Gunakan:**

```ts
items.filter(Boolean);
values.map(Number);
```

### 6. Rust: preferensi yang sama

**Jangan:**

```rust
.map_err(|error| error.to_string())
```

**Gunakan:**

```rust
.map_err(ToString::to_string)
```

*(Berlaku bila konversi sudah tersedia sebagai referensi fungsi; jangan memaksa bila closure memang membawa logika tambahan.)*

---

# 6. Nama Constant

Constant juga tidak boleh menggunakan singkatan:

### Jangan:

```rust
const MAX_USR: usize = 100;
const MAX_REQ: usize = 10;
const TOOL_OPS: &[&str] = &["list", "read"];
```

### Gunakan:

```rust
const MAXIMUM_USERS: usize = 100;
const MAXIMUM_REQUESTS: usize = 10;
const TOOL_OPERATIONS: &[&str] = &["list", "read"];
```

(Nama environment variable seperti `FILE_OPS` adalah kontrak eksternal dengan `.env` — jangan diubah tanpa keputusan user.)

---

# 7. Utamakan Kode Ringkas & Standar Target Rust edition 2024

Kode harus ringkas jika logikanya tetap jelas. Proyek ini memakai Rust edition 2024. Manfaatkan idiom Rust yang stabil:

1. **Iterator adaptor** daripada loop berindeks manual (`iter().map()`, `filter()`, `find()`, `any()`).
2. **`?`** untuk propagasi error daripada `match` manual yang hanya mengembalikan error.
3. **`let-else`** untuk early return dari `Option`/`Result`.
4. **`match`** untuk percabangan multi-kasus daripada rantai `if/else if` panjang.
5. **DILARANG Menggunakan Sintaks Belum Stabil:** jangan gunakan fitur nightly/eksperimental — build harus lolos di toolchain stable (cargo 1.85+).

```rust
let reply = match status {
    StatusCode::OK => "Sukses",
    StatusCode::NOT_FOUND => "Tidak ditemukan",
    _ => "Status lain",
};
```

Jangan mengubah logika sederhana menjadi blok `if/elseif` atau `for` manual yang panjang bertele-tele.

---

# 8. Jangan Terlalu Verbose

### Jangan:

```rust
let is_user_active = false;

if user.active == true {
    is_user_active = true;
}
```

### Gunakan:

```rust
let is_user_active = user.active;
```

---

# 9. Early Return

Kurangi nesting menggunakan early return:

### Jangan:

```rust
if user.is_some() {
    if user.unwrap().is_active() {
        return user;
    }
}
```

### Gunakan:

```rust
let Some(user) = user else {
    return None;
};

if !user.is_active() {
    return None;
}

return Some(user);
```

---

# 10. Rust Strict Typing

Rust sudah statically typed — manfaatkan sepenuhnya:

* Setiap fungsi publik wajib punya tipe parameter dan return yang eksplisit (Rust memang mewajibkannya pada signature `fn`).
* Struct serde wajib `#[derive(Serialize, Deserialize)]` dengan tipe field eksplisit.
* Utamakan struct bertipe daripada `serde_json::Value` sebagai penampung umum; `Value` hanya dipakai bila bentuk JSON-nya memang dinamis (misal body request OpenAI-compatible yang diteruskan).

---

# 11. Rust String

String Rust selalu memakai double quote. Gunakan `format!` untuk interpolasi:

```rust
let message = format!("Project {project_id} tidak ditemukan");
```

Jangan membangun string dalam loop dengan `+` berulang; gunakan `push_str` atau `write!`.

---

# 12. Aturan Komentar Kode (Code Comments Rule)

1. **Bahasa:** Wajib menggunakan **Bahasa Inggris (*English*)**.
2. **Rust:** Komentar `//` dan doc comment `///` adalah idiom standar Rust dan **DIIZINKAN**. Larangan `//` di KoperTrack **TIDAK diadopsi** di sini: daftar bahasanya tidak mencakup Rust, dan seluruh `src/` memakai `//`.
3. **TypeScript/Vue:** `//` adalah konvensi yang sudah ada di seluruh `ui/` (puluhan komentar di `useBridge.ts` dkk). Aturan blok `/* */` KoperTrack **TIDAK diadopsi** untuk TS/Vue — mengubahnya berarti menulis ulang seluruh komentar yang ada. Bila user memutuskan sebaliknya, itu retrofit terpisah.
4. **Doc Comment Fungsi (Rust):** Setiap fungsi publik sebaiknya punya doc comment `///` singkat yang menjelaskan tujuan (*why/intent*), bukan mengulang apa yang sudah jelas dari kode.
5. **Komentar Penjelasan Singkat:** Tulis dalam satu baris (`// ...`). DILARANG memberi penomoran berurutan (`// 1.`, `// 2.`).
6. **Isi Komentar:** Komentar harus menjelaskan alasan (*why/intent*), bukan mengulang apa yang sudah jelas dari kode (*what*).

### Contoh yang Benar:

```rust
/// A headed login browser opened by `POST /api/accounts/{id}/login/start`.
/// It is a second Edge process on the account's own profile dir and never
/// disturbs the serving browser.
struct LoginSession {
    /* Totals must match details so a discrepancy is visible at the track level */
}
```

### Jangan:

```rust
// update status
// 1. First step
// 2. Second step
```

---

# 13. Aturan Fallback Nilai (Nullish Coalescing vs Logical OR)

Pada kode frontend (Vue, TypeScript, JavaScript):

1. **Ekspresi Fallback Nilai:** WAJIB menggunakan operator nullish coalescing `??` untuk nilai default/fallback (bukan logical OR `||`). Nilai falsy yang sah (string kosong `''`, angka `0`, boolean `false`) tidak boleh tertimpa oleh nilai fallback.
2. **Kondisi Boolean / IF Logic:** Logical OR `||` HANYA untuk percabangan boolean (`if (...)`, `v-if="..."`, ternary condition, atau pengembalian nilai boolean murni).

### Contoh yang Benar:

```ts
/* Fallback values must use nullish coalescing ?? */
const projectId = selectedProject?.id ?? 'default';
const timeout = configuration.replyTimeout ?? 180;
const items = projects.value ?? [];

/* Logical OR || is only allowed for boolean conditions */
if (target === '/status' || target === '/logs') {
    return true;
}
```

### Jangan:

```ts
/* WRONG: using || for fallback expressions */
const projectId = selectedProject?.id || 'default';
const timeout = configuration.replyTimeout || 180;
```

**Rust:** Rust tidak punya koersi falsy — padanan aturannya adalah memakai kombinator `Option` (`unwrap_or`, `unwrap_or_default`, `or`) dan jangan pernah memperlakukan string kosong atau `0` sebagai "tidak ada" tanpa alasan eksplisit.

---

# 14. Arsitektur Proyek

```text
src/
├── main.rs       # CLI: login / probe / serve; baca .env + buka DB
├── server.rs     # Router axum + semua handler HTTP
├── browser.rs    # Driver browser (chromiumoxide/CDP): ask, inspect, screenshot
├── agent.rs      # Protokol tool (list/read/write/...) + policy file tools
├── localfs.rs    # Filesystem tersandbox di bawah FILES_ROOT
├── config.rs     # Config + selector default
├── db.rs         # SQLite: skema + semua query (satu-satunya tempat SQL)
├── store.rs      # ProjectStore (project + riwayat chat)
└── accounts.rs   # AccountStore (akun muse.ai + profile dir)

ui/
├── nuxt.config.ts
└── app/
    ├── app.vue            # <UApp> root
    ├── layouts/default.vue
    ├── pages/             # index (chat baru), chat/[id], status, logs, projects, config
    ├── components/        # Navbar, ProjectSelect, MonitorDialog, ModalConfirm, chat/*
    └── composables/       # useBridge, useChats, useConnectionStatus, useThemePaint
```

* SQL hanya ada di `db.rs`. Handler di `server.rs` tidak menulis SQL mentah.
* State aplikasi (`ApplicationState`) dipegang server; browser serve adalah satu worker tunggal (lihat §17).
* Jangan menambah file/layer baru tanpa alasan — ikuti pola yang sudah ada.

---

# 15. Standar Database (SQLite)

Satu file `bridge.db` (WAL) di sebelah `.env`. Skema didefinisikan di `src/db.rs` (`CREATE TABLE IF NOT EXISTS`).

## 15.1 Tabel

| Tabel | Kolom |
| --- | --- |
| `meta` | `key`, `value` |
| `accounts` | `id`, `name`, `profile_dir` |
| `projects` | `id`, `url`, `folder`, `updated`, `account_id` |
| `config` | `key`, `value` |
| `selectors` | `name`, `value` |
| `logs` | `id`, `time`, `project`, `status`, `duration_milliseconds`, `prompt_chars`, `stream` |
| `chat_messages` | `id`, `project_id`, `thread_uuid`, `role`, `content`, `media_json`, `reply_to`, `created_at` |

## 15.2 Aturan Penamaan Kolom

* Nama kolom memakai kata lengkap (lihat §2.1). `duration_ms` di `logs` pernah memakai singkatan satuan; sudah di-rename menjadi `duration_milliseconds` saat retrofit 2026-12-03.
* ID project/akun adalah slug teks (`default`, `pribadi`), bukan UUID. `thread_uuid` adalah UUID thread muse.ai (dari URL side chat).
* Waktu disimpan sebagai teks ISO waktu lokal (`chrono::Local`). Belum ada aturan konversi UTC — jangan diasumsikan, jangan diubah diam-diam (belum diputuskan).

## 15.3 Migrasi

* **Tidak ada migrasi ALTER TABLE di kode selama masih development** (keputusan user 2026-12-03). Perubahan skema dilakukan dengan mengedit `CREATE TABLE` di `db.rs`, dan file `bridge.db` yang sudah ada diedit manual (SQL langsung).
* File JSON lama (`projects.json`, `accounts.json`, `selectors.json`) hanya diimpor sekali saat start pertama; sesudah itu tidak dibaca lagi. Boleh tetap ada di disk sebagai backup.

---

# 16. Multi-Akun & Isolasi

Pengganti aturan multi-tenancy KoperTrack — di sini isolasinya antar akun muse.ai, bukan antar tenant:

1. **Satu akun aktif dalam satu waktu.** Akun aktif memiliki browser beserta profile dir-nya. Akun `default` memakai `profile/`; akun lain memakai `profiles/<id>/`.
2. **Project terikat ke akun pembuat thread-nya** (`projects.account_id`). Daftar project hanya menampilkan project milik akun aktif. Chat ke project milik akun lain ditolak server dengan error yang jelas.
3. **Switch akun me-restart browser** ke profile akun tujuan. Chat yang datang saat switch ditolak 503; `/api/status` melaporkan `switching: true` sampai selesai.
4. **Jangan pernah percaya `account_id`/`project_id` dari input client** tanpa memeriksa kepemilikan di server (cek di handler, bukan hanya di UI).
5. **Hapus akun adalah hapus total:** `DELETE /api/accounts/{id}` menghapus record akun, folder `profiles/<id>/`, serta semua project, chat, dan log milik akun itu dalam satu transaksi. Akun aktif tidak boleh dihapus.
6. **Sesi login bersifat privat.** `profile/` dan `profiles/` tidak pernah di-commit dan tidak pernah dibaca/ditulis lewat file tools.

---

# 17. API & Alur Chat

## 17.1 Route

| Route | Auth | Catatan |
| --- | --- | --- |
| `POST /ai/chat/completions` | Bearer | Kanonik. Mendukung `stream: true` (satu chunk SSE berisi balasan penuh). |
| `GET /ai/models` | Bearer | Nama model yang dikonfigurasi + `muse:<project>` per project. |
| `GET /v1/models`, `POST /v1/chat/completions` | Bearer | Alias legacy (klien OpenAI mengharapkan `/v1`). |
| `GET /health` | — | Apakah browser sudah start. |
| `GET /` | — | Dashboard (Nuxt statis; 503 bila belum di-build). |
| `/api/status`, `/api/logs`, `/api/projects`, `/api/projects/{id}/messages`, `/api/config`, `/api/selectors`, `/api/probe`, `/api/accounts`, `/api/accounts/{id}/switch`, `/api/accounts/{id}/login/start\|finish\|cancel`, `/api/monitor/screenshot` | Bearer | API manajemen. |

## 17.2 Aturan Alur

* Hanya pesan user terbaru yang diketik ke muse.ai — muse.ai menyimpan sendiri riwayat percakapannya. System prompt dari client TIDAK diteruskan.
* Satu-satunya injeksi server adalah `identity_instruction` (config): digabung ke prompt turn pertama project yang belum punya riwayat, dan TIDAK PERNAH disimpan sebagai pesan chat. Kosong = nonaktif.
* Request chat berjalan berurutan lewat satu browser worker (satu halaman Edge). Antrean mpsc cap 64; timeout per request = `reply_timeout` + 60 detik. `/health` dan `/api/*` tidak ikut antre.
* Balasan dianggap selesai bila teksnya berhenti berubah selama `settle_seconds` dan tombol stop sudah hilang.
* **Handler harus tetap tipis.** Validasi input di server (serde + pengecekan eksplisit di handler). Auth Bearer dicek di server (`check_auth` di `server.rs`) — DILARANG hanya mengandalkan pengecekan di UI.
* Semua route `/api/*` dan `/ai/*` wajib lewat `check_auth`; hanya `/health` dan `/` yang publik.

## 17.3 Pemilihan Project

Urutan: header `X-Project`, field `project`, nama model `muse:<project>`, prefix `@<project>` pada pesan user terbaru, atau working directory di bawah `FILES_ROOT`. Setiap project punya side chat muse.ai sendiri yang diingat di `bridge.db`.

---

# 18. File Tools & Keamanan

Aturan sandbox di `agent.rs` / `localfs.rs` (sumber: README.md) — JANGAN dilonggarkan tanpa keputusan user:

* Path relatif terhadap `FILES_ROOT`. `..`, path absolut, drive letter, dan symlink yang keluar dari root ditolak.
* `.git/` tidak pernah bisa diakses.
* File `.env`, `.env.*`, `*.pem`, `*.key`, `*.p12`, `id_rsa*`, `*.kdbx` tidak pernah dibaca/ditulis.
* Tulis dibatasi 1 MB. Baca dipotong 20.000 karakter.
* Setiap request maksimal `MAX_TOOL_STEPS` ronde tool (default 8).
* `delete` mati kecuali ditambahkan ke `FILE_OPS`.
* Log hanya mencatat tool, path, dan status hasil — tidak pernah isi file.
* **Apapun yang dibaca dari folder project akan dikirim ke server muse.ai.** Arahkan bridge hanya ke folder yang memang boleh dibagikan.
* `BRIDGE_API_KEY` hanya hidup di `.env` — tidak pernah disimpan di DB dan tidak pernah diekspos lewat API. Jangan pernah mencetak nilainya ke log/chat/file.

---

# 19. Vue 3 & Nuxt UI Standar

Untuk frontend (`ui/`, Nuxt 4 + Nuxt UI v4):

* Wajib Vue Composition API dengan `<script setup lang="ts">`.
* Gunakan komponen Nuxt UI yang tersedia (`UButton`, `UTable`, `UModal`, `UInput`, `USelectMenu`, dll) daripada membuat elemen HTML mentah.
* **Selalu bungkus dalam `<UApp>`:** root aplikasi di `ui/app/app.vue` (toaster, modal, context provider).
* **Wajib Semantic Colors:** gunakan class semantik (`text-highlighted`, `text-muted`, `bg-elevated`, `border-muted`), jangan gunakan palette Tailwind mentah seperti `text-gray-500`.
* **Format Icon:** gunakan format `i-lucide-{name}` (contoh: `i-lucide-message-circle`, `i-lucide-eraser`, `i-lucide-reply`).
* **DILARANG Menggunakan Atribut HTML Mentah `title="..."`:** untuk petunjuk hover/hint pada icon button dan kontrol UI, **WAJIB** membungkus elemen dengan komponen `<UTooltip text="...">` dari Nuxt UI, agar tampilan tooltip seragam dan konsisten dengan tema.
* Derivasi state wajib menggunakan `computed()`, jangan membuat `ref` duplikat atau `watch` yang tidak perlu.
* State server (project, akun, status koneksi) diambil lewat composable di `ui/app/composables/` (`useBridge`, `useChats`, `useConnectionStatus`, `useThemePaint`) — jangan memanggil `fetch` mentah dari komponen.
* Modal memakai `UModal` (dialog konfirmasi: `ModalConfirm.vue`; Monitor: `MonitorDialog.vue`; tambah akun: dialog di `layouts/default.vue`).
* **Tidak berlaku di sini:** pola Multi-View Card/Table/Chart, `DraggableModal`, `UFormFieldTooltip`/`UFormFieldNumbering`, dan input tanggal `UInputDate` + `UCalendar` — komponen/pola itu milik KoperTrack dan tidak ada di proyek ini. Bila suatu hari dibutuhkan, itu keputusan terpisah, bukan adopsi diam-diam.

---

# 20. Bahasa, Response & Tipografi UI

## 20.1 UI Berbahasa Indonesia (Penyimpangan Disengaja dari KoperTrack)

* **Seluruh antarmuka (UI) memakai Bahasa Indonesia** — lima halaman (Chat, Status, Logs, Projects, Config) sudah Indonesia. Ini adalah penyimpangan yang disengaja dari aturan KoperTrack "English Only" dan sudah diputuskan.
* **Backend/API tetap Bahasa Inggris:** pesan error validasi, pesan HTTP exception, dan response JSON memakai Bahasa Inggris.
* Jangan mencampur bahasa secara diam-diam per halaman.

## 20.2 DILARANG Menggunakan Tanda Kurung `()` pada Teks UI

* **Teks UI TIDAK BOLEH mengandung tanda kurung `()`**.
* Gunakan pemisah yang bersih seperti tanda gelombang `~` atau kalimat langsung:
  * `Bersihkan tampilan (riwayat di muse.ai tetap ada)` menjadi `Bersihkan tampilan ~ riwayat di muse.ai tetap ada`

## 20.3 DILARANG Menggunakan Tanda Hubung `-` pada Istilah & Frasa UI

* **Teks UI TIDAK BOLEH menggunakan tanda hubung `-` untuk kata majemuk atau frasa penghubung.**
* Gunakan spasi terpisah atau istilah bersih:
  * `Multi-Tenant` menjadi `Multi Tenant`
  * `Sign-in` / `Sign-out` menjadi `Sign in` / `Sign out`

## 20.4 Standar Header Modal

* Judul modal memakai Bahasa Indonesia yang singkat dan menjelaskan tindakan: `Tambah akun muse.ai`, `Monitor Browser`.
* Format pembuatan: `Tambah <Entitas>`. Format pembaruan (edit) belum diputuskan — belum ada modal edit di UI ini.

## 20.5 Standar Header Tabel & Title Case

* **Seluruh kolom header tabel WAJIB Title Case** (contoh yang sudah ada di halaman Logs: `Waktu`, `Project`, `Status`, `Durasi`, `Panjang Prompt`).
* Skeleton loading wajib menyamakan tinggi baris dan padding dengan tampilan aslinya agar transisi mulus.
* **Empty State Konsisten:** tampilan tabel wajib tetap menampilkan header tabel secara utuh saat data kosong.

## 20.6 Standar Header (Truncation Satu Baris)

* Judul di `Navbar` (slot kiri) wajib tetap sebaris dan ter-truncate (`min-w-0` + `truncate`), mengikuti pola yang sudah ada di `ui/app/components/Navbar.vue`.

---

# 21. URL & Routing

## 21.1 Tidak Boleh Menggunakan `-` atau `_` pada URL Halaman

URL halaman TIDAK BOLEH menggunakan tanda minus `-` maupun garis bawah `_`. Gunakan `/` untuk hierarki:

```text
/chat
/status
/logs
/projects
/config
```

Routing memakai file-based routing Nuxt (`ui/app/pages/`): satu file = satu route. Jangan membuat route manual di luar itu.

Catatan: route API mengikuti konvensi OpenAI (`/ai/chat/completions`) dan pola `/api/...` yang sudah ada — itu kontrak eksternal, bukan URL halaman.

## 21.2 Nama Route

Tidak ada sistem nama route hierarkis di proyek ini (aturan `luggage.track.index` milik Laravel — tidak berlaku). Navigasi memakai path string (`navigateTo('/chat/...')`).

---

# 22. Standar Desain

Dipertahankan dari KoperTrack:

* Dilarang menggunakan gradien ungu-biru mengambang yang umum pada template AI generik.
* Dilarang membuat semua elemen berbentuk kapsul. Tombol dan form input menggunakan sudut tegas proporsional (`rounded-md` atau `rounded-lg`).
* Dilarang menggunakan bayangan berlebih. Gunakan `shadow-xs` atau `shadow-2xs` untuk batas elevasi fungsional.
* Dilarang menggunakan tanda strip panjang (*em dash*) dalam copy/teks antarmuka. Gunakan koma, titik dua, atau tilde (`~`).
* Seluruh tombol dan kontrol interaktif wajib memiliki fungsi aksi nyata atau feedback validasi yang jelas.
* Kode teknis wajib monospace: nama selector, nama kolom, dan angka yang dibandingkan secara vertikal.

## 22.1 Scrollbar ala KoperTrack

* Scrollbar **tersembunyi secara default, muncul saat konten di-hover, tanpa arrow, lebar 6px** — mengikuti standar KoperTrack, dipasang sekali secara global di `ui/app/assets/css/main.css` supaya berlaku di halaman, dialog, dan popup.

## 22.2 Animasi Perpindahan Dark/Light ala KoperTrack

* Ganti tema memakai View Transitions API: **circle reveal 700 ms dari posisi pointerdown terakhir** (`ui/app/composables/useThemePaint.ts`), jendela transisi warna 300 ms, fallback instan bila tidak didukung / `prefers-reduced-motion` / SSR.
* Tombol switch adalah `UColorModeButton` di `Navbar.vue`; jangan ganti perilakunya tanpa alasan.

---

# 23. Transaksi Database

Jika beberapa operasi database harus berhasil atau gagal bersamaan, bungkus dalam satu transaksi rusqlite.

Penghapusan akun beserta project, chat, dan log-nya adalah satu transaksi — tidak boleh ada yang terhapus sebagian.

---

# 24. Yang TIDAK Termasuk / Belum Diputuskan

## 24.1 Jangan Tambahkan Tanpa Keputusan Eksplisit User

* Desktop shell (Tauri vs Electron) — belum diputuskan.
* Ekstraksi audio lewat intersepsi jaringan CDP — jalur yang belum dicoba.
* Dukungan video — tidak tersedia untuk akun/region ini.
* Batas pertumbuhan `chat_messages` (riwayat + media data URL tumbuh tanpa batas; hanya ada cap 16M karakter per item media) — belum diputuskan.
* Login akun `tes` (terdaftar, belum pernah login) — menunggu user.

Jika fitur di atas diminta nanti, putuskan dulu, lalu implementasikan sebagai perubahan terpisah — bukan diselipkan diam-diam.

## 24.2 Yang TIDAK Berlaku dari KoperTrack

Bagian-bagian ini ada di AGENTS.md KoperTrack tetapi **TIDAK berlaku** untuk MuseAIBridge — jangan disalin seolah berlaku:

* Multi-tenancy (spatie/laravel-multitenancy), Landlord vs Tenant DB, `HybridTenantFinder`.
* Modul `nwidart/laravel-modules`, Blueprint macros, Eloquent Attributes, Form Request, Orion/Sanctum.
* Domain trip / traveler / koper / hotel move / track, Spatie Media Library, nomor dokumen sekuensial.
* Flutter, Firebase Cloud Messaging, data wilayah (provinsi/kota).
* `UFormFieldTooltip` / `UFormFieldNumbering`, Multi-View Card/Table/Chart, `DraggableModal`, input tanggal `UInputDate` + `UCalendar`.

---

# 25. Alur Kerja Pengembangan

1. Baca `README.md` sebelum mengembangkan fitur. Tidak ada PRD untuk proyek ini.
2. Jika ada keraguan domain (terutama selector muse.ai yang bisa berubah sewaktu-waktu), tanyakan atau catat sebagai keputusan terbuka — jangan menebak selector atau markup.
3. Ikuti pola yang sudah ada: handler di `server.rs`, query di `db.rs`, state di `ApplicationState`, composable di `ui/app/composables/`.
4. Sebelum menganggap pekerjaan selesai, jalankan:

   ```powershell
   cargo fmt
   cargo test
   cd ui; pnpm generate
   ```

   `cargo test` memakai fake browser (tidak butuh akun muse.ai / Chromium). Uji nyata (`probe` + satu request sungguhan) tetap wajib untuk perubahan yang menyentuh halaman muse.ai.
5. Jangan mengubah proyek lain. MuseAIBridge adalah proyek terpisah di `D:\Projects\Rust\MuseAIBridge`; perubahan di sini tidak boleh ditulis ke KoperTrack atau sebaliknya.
6. Jangan commit/push tanpa persetujuan eksplisit user.

## 25.1 Menjalankan & Memberhentikan Server

```powershell
cargo run -- login    # sekali, jendela terlihat; tekan Enter setelah login
cargo run -- probe    # cek selector, simpan probe.html
cargo run -- serve    # server + dashboard di http://127.0.0.1:8787/
```

Berhentikan server dengan membunuh PID `muse-bridge.exe` secara langsung — BUKAN PID cmd wrapper. Proses msedge orphan (yang command line-nya mengandung MuseAIBridge) dibunuh per PID juga. Build UI baru (`pnpm generate`) langsung live dari disk tanpa restart server; perubahan Rust butuh rebuild + restart.

---

# 26. Aturan Kepadatan Baris Kosong (Compact Formatting)

`cargo fmt` (rustfmt) tidak otomatis menghapus satu baris kosong tunggal yang sudah terlanjur ada di antara statement biasa — sama seperti Pint di KoperTrack:

1. **DILARANG memberi enter kosong yang tidak perlu** di antara statement yang berurutan dan masih satu alur logika (termasuk sebelum `return` atau `?`, atau antar assignment berurutan).
2. **Contoh yang Benar:**

   ```rust
   let user = load_user(&database, user_id)?;
   let seconds = session.expires_in();
   return Err(session_error(seconds));
   ```

3. **Berlaku lintas stack:** Aturan yang sama berlaku untuk Rust dan TypeScript/Vue.
4. Gunakan baris kosong secukupnya hanya untuk memisahkan blok logika besar yang benar-benar berbeda atau antar fungsi/struct sesuai konvensi.

<!-- antislop:start -->
## antislop
For UI, copy, people, mobile layout, or code comments work, read `C:\Users\syifarahmat.id\.gemini\config\skills\antislop\SKILL.md` (core) and then the skill for the task:
- UI / visual: `C:\Users\syifarahmat.id\.gemini\config\skills\antislop-ui\SKILL.md`
- Copy & text: `C:\Users\syifarahmat.id\.gemini\config\skills\antislop-copywriting\SKILL.md`
- People: `C:\Users\syifarahmat.id\.gemini\config\skills\antislop-human\SKILL.md`
- Mobile / responsive: `C:\Users\syifarahmat.id\.gemini\config\skills\antislop-layoutmobile\SKILL.md`
- Code comments: `C:\Users\syifarahmat.id\.gemini\config\skills\antislop-code\SKILL.md`
Before starting, follow the core's "Two Usage Modes" section in strict order: explicit session instruction first, then global preference, then ask. A session instruction always wins. For a resolved mode, say `antislop active: <mode> (session override).` or `antislop active: <mode> (global preference).` once before presenting findings or making edits, using the actual mode and source.
<!-- antislop:end -->
