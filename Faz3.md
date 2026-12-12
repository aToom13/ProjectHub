# Faz 3: Terminal Çalışma Alanı ve MCP

- Aynı Podman projesinde birden fazla terminal sekmesi aç. Projeler arasında geçerken sekmeleri ve çalışan uygulamaları koru.
- TUI kapandıktan sonra canlı terminallere yeniden bağlan. Proje ekranında uygulamaları ve Podman yan servislerinin durumunu göster.
- TUI’den ayrılmayı, tek bir terminali kapatmayı ve projeyi durdurmayı ayrı işlemler olarak sun.
- Gerçek Podman ve PTY testlerinden sonra MCP üzerinden proje keşfi, durum, host tanılama ve konuk komutu çalıştırma araçlarını aç.

Canlı terminal ve uygulama oturumları için host üzerinde tmux kullanılır. MCP istemcisi `phub mcp` komutunu stdio üzerinden başlatır. [Kullanım kılavuzu](docs/usage.md)

---

# Arşiv: Önceki Tauri v2 taslağı

Bu bölüm eski tasarım kararlarının kaydıdır. Güncel Faz 3 kapsamı üstteki çalışma alanı ve MCP planıdır.

**Hedef:** Faz 1 ve Faz 2'de olgunlaşan `projecthub-core` motorunun üzerine, projeleri tek ekrandan yönetmeyi sağlayan hafif, yerel (native) bir **Tauri v2** masaüstü uygulaması inşa etmek; gömülü terminal, tek tıkla GUI uygulama başlatma, canlı disk/kaynak izleme ve iki aşamalı güvenli silme deneyimi sunmak.

**Ön Koşul:** Faz 1 ve Faz 2 özellikleri `projecthub-core` içinde tamamlanmış ve CLI üzerinden doğrulanmış olmalıdır.

---

## 0. Zorunlu Agent Skill'leri (Faz 3)

Faz 3 hem Rust sistem arka ucu (`src-tauri`) hem de görsel masaüstü arayüzü (`ui`) içerdiği için aşağıdaki dört skill zorunlu olarak birlikte kullanılır:

| Skill | Konum | Faz 3 Kullanım Amacı |
| :--- | :--- | :--- |
| **`$rust-skills`** | `~/.agents/skills/rust-skills/SKILL.md` | `src-tauri` içindeki IPC komutları (`commands.rs`), çoklu iş parçacıklı `portable-pty` oturum yönetimi (`pty.rs` — `conc-`, `own-`, `err-`) ve telemetri kodu için. |
| **`$frontend-design`** | `~/.codex/skills/frontend-design/SKILL.md` | Kod yazmadan **önce** 2 aşamalı tasarım planı (palette, tipografi, ASCII yerleşim, ilkeler) çıkarma; jenerik SaaS kart şablonlarından uzak, Linux geliştirici/sistem konsoluna özgü arayüz ve net aktif mikro-metinler üretme. |
| **`$better-colors`** | `~/.codex/skills/better-colors/SKILL.md` | OKLCH tabanlı nötr/vurgu renk rampaları, primitive vs semantik rol token mimarisi (`--color-bg-surface`, `--color-accent-solid`), durum renklerinin (`running`, `stopped`, `drifted`, `error`) ≥15° ton ayrımı ve ölçülmüş WCAG kontrast kontrolü. |
| **`$control-cli`** | `~/.codex/skills/control-cli/SKILL.md` | Gömülü `pty.rs` + `xterm.js` terminal davranışının gerçek CLI PTY akışlarıyla (resize, Ctrl-C, zombi süreç bırakmama) uyumunun karşılaştırmalı doğrulanması. |

---

## 1. Mimari İlke: Çekirdekle Doğrudan Bağlantı

Tauri arka ucu (`crates/phub-desktop/src-tauri`), `phub` CLI ikili dosyasını subprocess olarak çağırıp metin parse **etmez**. Doğrudan `projecthub-core` crate'ini Rust bağımlılığı olarak kullanır:

```text
ProjectHub/
└── crates/
    ├── projecthub-core/     # Tek kaynak gerçeklik (Faz 1 + Faz 2)
    ├── phub-cli/            # Terminal istemcisi
    └── phub-desktop/        # Faz 3: Tauri v2 Masaüstü Uygulaması
        ├── src-tauri/       # Rust IPC köprüsü, PTY yöneticisi, tray, Tauri state
        │   ├── Cargo.toml   # projecthub-core + tauri v2 + portable-pty
        │   └── src/
        │       ├── main.rs
        │       ├── commands.rs   # Tauri invoke komutları
        │       ├── pty.rs        # Gömülü terminal PTY yöneticisi
        │       └── telemetry.rs  # Canlı konteyner/disk/port telemetrisi
        └── ui/              # Frontend (TypeScript + Vite + React)
```

---

## 2. Rust ↔ Frontend IPC Kontratı (Tauri v2)

### 2.1. Komutlar (`#[tauri::command]`)

| Komut | Girdi | Çıktı / Akış | Açıklama |
| :--- | :--- | :--- | :--- |
| `list_projects` | `—` | `Vec<ProjectSummaryDto>` | Kayıtlı tüm projeler, canlı durum (`running`/`stopped`/`missing`), şablon, izole `$HOME` boyutu ve drift bayrağı |
| `get_project_detail` | `project_id` | `ProjectDetailDto` | Tam `projecthub.yaml` içeriği, bağlı cihazlar, dışa aktarılan `.desktop` uygulamaları, aktif portlar |
| `create_project` | `CreateRequest`, `Channel<ProgressEvent>` | `ProjectSummaryDto` | Proje oluşturur; imaj pull ve `setup` loglarını gerçek zamanlı `Channel` üzerinden UI'a akıtır |
| `start_project` / `stop_project` | `project_id` | `()` | Konteyner/Pod başlatma veya durdurma |
| `apply_project_config` | `project_id`, `ProjectConfig`, `Channel<ProgressEvent>` | `()` | `projecthub.yaml` günceller ve izole `$HOME`'u koruyarak konteyneri yeniler |
| `clean_project` | `project_id` | `CleanResultDto` | **1. Aşama Silme:** Konteyner + izole `$HOME` + `.desktop` kısayolları silinir; açılan disk alanı raporlanır |
| `delete_project` | `project_id`, `confirm_name` | `()` | **2. Aşama Silme:** Sunucu tarafında `confirm_name == project.name` doğrulaması olmadan çalıştırmaz |
| `launch_exported_app` | `project_id`, `app_id` | `()` | Konteyner içi GUI uygulamasını arka planda (detached) başlatır |
| `scan_host_devices` | `—` | `Vec<HostDeviceDto>` | Faz 2 `devices.rs` üzerinden USB/seri/kamera listesini döner |
| `run_doctor` | `—` | `DoctorReportDto` | Sistem uyumluluk ve donanım geçiş denetimi |

### 2.2. Gömülü Terminal ve Canlı Akış (`pty.rs` & `tauri::ipc::Channel`)

Kullanıcı masaüstü uygulamasından tek tıkla proje içine terminal açabilmelidir:
1. Frontend `spawn_terminal(project_id, cols, rows, on_output: Channel<Vec<u8>>)` komutunu çağırır.
2. Rust tarafı `portable-pty` ile gerçek bir Linux PTY çifti oluşturur ve içinde `podman exec -it <container> ...` çalıştırır.
3. PTY okuma thread'i ham ANSI çıktıyı `on_output.send(bytes)` ile anında frontend'deki `xterm.js` örneğine aktarır.
4. Klavye girdisi `write_terminal(session_id, data)` ile, pencere boyutu değişikliği `resize_terminal(session_id, cols, rows)` ile iletilir.
5. Sekme kapatıldığında veya `clean`/`delete` tetiklendiğinde ilgili tüm PTY oturumları temizce sonlandırılır (`SIGHUP`/drop).

---

## 3. Arayüz Ekranları, Tasarım İlkeleri ve Kullanıcı Akışları

Arayüz bir "dekoratif SaaS dashboard" değil, sistem mühendisinin operasyon konsolu olacak şekilde tasarlanır.

### 3.1. Tasarım ve Renk Sistemi Gereksinimleri (`$frontend-design` + `$better-colors`)
1. **İki Aşamalı Tasarım Planı (`$frontend-design`):** `crates/phub-desktop/ui` altında bileşen yazılmadan önce 4–6 adlandırılmış renk, tipografi rolleri (kod/yol/portlar için monospace + arayüz için net sans), ASCII yerleşim taslağı ve tasarım ilkeleri belirlenir; genel AI şablon klişeleri (tek tip yuvarlatılmış kart yığınları, ALL-CAPS eyebrow etiketleri, gereksiz gradyan arka planlar) elenir.
2. **OKLCH Token Mimarisi (`$better-colors`):**
   - Bileşen dosyalarında ham hex/`oklch()` değeri kullanılmaz; yalnızca role dayalı semantik token'lar (`--color-bg-canvas`, `--color-bg-surface`, `--color-text-primary`, `--color-accent-solid`, `--color-border-subtle`) tüketilir.
   - Birincil vurgu tek bir aktif aksiyonda kullanılır; durum rozetleri (`running`, `stopped`, `drifted`, `error`) birbirinden en az `15°` OKLCH ton farkıyla ayrılır ve yalnızca renkle değil metin/ikon ile birlikte ifade edilir.
   - Gömülü `xterm.js` terminal teması aynı semantik yüzey/metin token'larından beslenir ve tüm metin-arka plan çiftleri için kontrast ölçümü doğrulanır.

### 3.2. Ana Görünümler ve Akışlar

1. **Projeler Genel Bakış (Hub):**
   - Duruma göre filtrelenebilir proje listesi (Çalışıyor / Durduruldu / Kurulmamış).
   - Her proje kartında: Ad, taban imaj (`osrf/ros:jazzy-desktop-full`), canlı durum, kullanılan disk (`İzole Home + Konteyner`), hızlı butonlar (`Terminal`, `Durdur/Başlat`, `Temizle`).
   - "Yeni Proje" sihirbazı: Şablon seçimi (`ubuntu`, `arch`, `python`, `ros2-jazzy`, `node`, özel imaj veya `Containerfile`), donanım/GUI anahtarları, canlı kurulum log terminali.

2. **Proje Çalışma Ekranı (Project Workspace):**
   - **Üst Çubuk:** Proje adı, durum rozeti, `IDE Aç (phub code)`, `Klasörü Aç`, `Durdur`, `Ortamı Sıfırla (Clean)`, `Projeyi Sil (Delete)`.
   - **Gömülü Terminal Sekmeleri:** Aynı proje içinde birden fazla kabuk sekmesi (ör. bir sekmede `ros2 launch`, diğerinde `colcon build`).
   - **Uygulama Başlatıcı Paneli:** Export edilmiş GUI uygulamaları (Gazebo, RViz2 vb.) tek tıkla başlatma düğmeleri.
   - **Donanım & Ağ Sekmesi:**
     - GPU, X11/Wayland, Ses, Host Network, Host IPC durumları ve açık/kapalı anahtarları.
     - Canlı USB/Seri Port tarayıcı: Takılı cihazı görüp tek tıkla `projecthub.yaml`'a ekle ve `Apply` ile uygula.
     - Konteyner içinde dinlenen açık TCP/UDP portların canlı listesi (`/proc/net/tcp` veya `ss` üzerinden).

3. **Güvenli Silme Diyalogları:**
   - **Ortamı Sıfırla (`Clean`):** Silinecek konteyner adını, `~/.local/share/projecthub/envs/<id>` yolunu ve geri kazanılacak disk boyutunu listeler; proje kodlarına dokunulmayacağını açıkça vurgular.
   - **Projeyi Tamamen Sil (`Delete`):** Proje kod klasörü dahil her şeyin silineceğini uyarır ve onay için kullanıcının proje adını birebir yazmasını ister.

4. **Sistem Sağlığı (`Doctor` & Depolama):**
   - Podman sürümü, rootless durumu, GPU (DRI/CDI), Wayland/X11, PipeWire durumları.
   - Toplam disk kullanımı dökümü (`podman system df` + tüm projelerin `envs/` boyutu) ve kullanılmayan imajları temizleme (`Prune Unused Images`).

---

## 4. Sistem Tepsisi (System Tray) ve Masaüstü Entegrasyonu

- `tauri::tray::TrayIconBuilder` ile opsiyonel arka plan tepsi ikonu:
  - O anda çalışan projeleri listeler.
  - Herhangi bir projenin dışa aktarılmış GUI uygulamasını veya harici terminalini tek tıkla açar.
  - "Tüm Çalışan Ortamları Durdur" aksiyonu sunar.
- Kullanıcı ana pencereyi kapattığında çalışan konteynerler arka planda kesintiye uğramaz; tepsi üzerinden veya tekrar açarak yönetmeye devam edebilir (uygulama kapanışı konteynerleri öldürmez, yalnızca açıkça `Stop` dendiğinde durdurur).

---

## 5. Linux Grafik & Paketleme Dikkat Noktaları

> [!WARNING]
> **WebKitGTK + Wayland Render Uyumluluğu:** CachyOS/Arch Linux üzerinde Wayland + Tauri (`webkit2gtk-4.1`) kullanırken bazı GPU/compositor kombinasyonlarında DMA-BUF hızlandırma sorunu yaşanabilmektedir.
> Paketleme ve çalıştırma sürecinde Intel `i915` / AMD / NVIDIA Wayland oturumlarında pencere render'ı doğrudan doğrulanacak; gerekirse başlatma sarmalayıcısında güvenli fallback ve kullanıcı ayarı sunulacaktır.

### Dağıtım Formatları
- **Öncelik 1 — Arch / CachyOS Paketi (`PKGBUILD`):** `phub` CLI + `phub-desktop` ikili dosyaları, `.desktop` girişi ve sistem ikonlarını tek pakette kurar. `podman` paket bağımlılığı olarak tanımlanır.
- **Öncelik 2 — `.deb` ve `AppImage`:** Ubuntu/Debian/Fedora kullanıcıları için `cargo tauri build` çıktısı.
- **Neden Flatpak Önerilmiyor?** Flatpak sandbox'ı host `/dev` aygıtlarını, kullanıcı proje klasörlerini ve rootless `podman` CLI'ını doğrudan çağırmayı kısıtlar (`flatpak-spawn --host` köprüsü gerektirir); bu yüzden yerel paketler (`.pkg.tar.zst`, `.deb`, `AppImage`) birincil dağıtım hedefidir.

---

## 6. Faz 3 Test ve Doğrulama Planı

1. **Rust IPC & PTY Testleri:**
   - `confirm_name` doğrulaması olmadan `delete_project` komutunun kesinlikle reddedildiğini doğrulayan birim testleri.
   - `pty.rs` oturum açma, yazma, yeniden boyutlandırma ve temiz kapatma (no zombie process) testleri.
2. **Frontend Testleri ve Görsel/Renk Denetimi:**
   - TypeScript tip kontrolü (`tsc --noEmit`) ve bileşen/state testleri.
   - İki aşamalı silme modalı onay akışı testleri.
   - `$better-colors` kurallarına göre tüm semantik token çiftlerinin ölçülmüş kontrast denetimi ve `$frontend-design` öz-eleştiri kontrolü.
3. **Canlı Masaüstü E2E Doğrulaması (CachyOS Wayland):**
   - Tauri penceresinden yeni `ros2-jazzy` / `ubuntu` projesi oluşturup canlı pull/kurulum loglarının aktığını doğrulama.
   - Gömülü `xterm.js` terminalinde `glxgears` / `rviz2` veya bir Python GUI penceresi başlatıp masaüstünde GPU hızlandırmalı pencerenin açıldığını doğrulama.
   - `Clean` butonuna basıldığında açık gömülü terminal sekmelerinin temiz kapandığını, ortamın silindiğini ve kodların korunduğunu doğrulama.

---

## 7. Faz 3 Tamamlanma Tanımı (Definition of Done)

- [ ] `src-tauri` kodu `$rust-skills` kurallarına uygundur; IPC/PTY testleri ve `cargo clippy -- -D warnings` geçer.
- [ ] UI tasarımı ve tema token sistemi `$frontend-design` ve `$better-colors` denetiminden (ölçülmüş kontrast dahil) geçmiştir.
- [ ] `crates/phub-desktop` doğrudan `projecthub-core` üzerinden tüm proje yaşam döngüsünü yönetir.
- [ ] Gömülü `xterm.js` + `portable-pty` terminali resize, renkler ve Ctrl+C sinyalleriyle sorunsuz çalışır (`$control-cli` referansıyla doğrulanmış).
- [ ] Canlı kurulum/pull logları donma olmadan UI'a akar.
- [ ] CachyOS Wayland üzerinde WebKitGTK render hatası olmadan çalışır ve `PKGBUILD` ile paketlenebilir.
- [ ] CLI (`phub`) ve Masaüstü GUI (`phub-desktop`) aynı `registry.json` ve `projecthub.yaml` dosyaları üzerinde %100 senkron çalışır.
- [ ] Aşağıdaki 4 bağımsız alt agent denetiminin tamamından `PASS` alınmış ve GitHub Actions CI yeşile dönmüştür.

---

## 8. Paralel Bağımsız Denetim, Revizyon Döngüsü ve GitHub Teslim Protokolü

Faz 3 hem sistem/PTY Rust katmanını hem de Tauri görsel arayüzünü içerdiği için uygulama tamamlandığında aşağıdaki zorunlu doğrulama döngüsü işletilir:

### 8.1. Git & GitHub Çalışma Akışı
1. İşleme başlamadan önce `git rev-parse --show-toplevel` çıktısının `/home/atom13/Projeler/ProjectHub` olduğu ve `main` dalından (`feat/faz3-tauri-desktop`) çalışıldığı doğrulanır.
2. `.github/workflows/ci.yml` dosyasına Faz 3 kontrolleri (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, frontend `tsc --noEmit` + build/test, `PKGBUILD` doğrulaması) eklenir.
3. `gh pr create` ile PR açılır, `gh run watch` ile CI takip edilir.

### 8.2. Paralel Bağımsız Alt Agent Denetimi
Geliştirme tamamlandığında aşağıdaki **4 bağımsız alt agent** paralel olarak çalıştırılır:

1. **Alt Agent 1 — Rust IPC, PTY & `$rust-skills` Denetçisi:**
   - `crates/phub-desktop/src-tauri` (`commands.rs`, `pty.rs`, `telemetry.rs`) kodlarını `$rust-skills` (`conc-`, `own-`, `err-`, `api-`, `test-`) ile denetler.
   - `delete_project` içinde sunucu taraflı `confirm_name` doğrulamasını, `pty.rs` kapanışında zombi süreç kalmamasını, `cargo clippy -- -D warnings` ve `cargo test --workspace` geçerliliğini doğrular.
2. **Alt Agent 2 — Tasarım, Renk Sistemi & UI Denetçisi (`$frontend-design` + `$better-colors`):**
   - Frontend kodunu `$frontend-design` (2 aşamalı tasarım planına uyum, AI-slop kart/gradyan/eyebrow klişelerinin yokluğu, hiyerarşi, klavye odağı, net aktif mikro-metinler) açısından denetler.
   - `$better-colors` kurallarına göre tüm renk token'larını (OKLCH rampaları, primitive vs semantik token ayrımı, ham hex/oklch sızıntısı olmaması, durum renklerinin ≥15° ton ayrımı ve ölçülmüş kontrast oranları) doğrular.
   - `tsc --noEmit`, frontend birim testleri ve silme onay modalı akışlarını test eder.
3. **Alt Agent 3 — Gömülü Terminal, Canlı Akış & `$control-cli` Eşlik Denetçisi:**
   - Gömülü `xterm.js` + `portable-pty` oturumlarının ANSI renkler, `resize`, `Ctrl-C`, sekme kapatma ve canlı `Channel` log akışı (`podman pull` / `setup`) davranışlarını test eder.
   - CLI (`phub`) ile masaüstü GUI (`phub-desktop`) arasında aynı `registry.json` / `projecthub.yaml` / `.desktop` dosyaları üzerinde %100 senkronizasyon olduğunu doğrular.
4. **Alt Agent 4 — Canlı Wayland E2E, Performans & Paketleme Denetçisi:**
   - CachyOS Wayland oturumunda WebKitGTK render kararlılığını (DMA-BUF/beyaz ekran/titreme yok) ve gerçek projede gömülü terminalden GPU hızlandırmalı GUI penceresi başlatmayı test eder.
   - `Clean` ve `Delete` sonrası açık PTY oturumlarının temiz kapandığını, UI açılış/bellek ayak izini ve `PKGBUILD` / `.deb` / `AppImage` paketleme çıktılarının doğruluğunu kontrol eder.

### 8.3. Revizyon ve Bitirme Kuralı
- 4 alt agent'tan gelen tüm tasarım, kontrast, PTY, performans ve kod bulguları önceliklendirilerek revize edilir.
- Her revizyondan sonra ilgili alt agent'lar ve tam CI paketi **yeniden** çalıştırılır.
- Tüm 4 bağımsız alt agent **`PASS (0 blocker, 0 kritik/orta bulgu)`** diyene ve GitHub Actions CI yeşil geçene kadar revizyon döngüsü devam eder.

---

## 9. Faz 3 Başlatma Prompt'u (Hazır Şablon)

Faz 1 ve Faz 2 `main` dalına birleştirildikten sonra Faz 3 için ajana doğrudan şu prompt verilebilir:

```text
$rust-skills $frontend-design $better-colors $control-cli

Önce klasördeki README.md, ARCHITECTURE.md, Faz1.md, Faz2.md ve Faz3.md dosyalarını eksiksiz oku ve mevcut kod tabanını incele.

GÖREV VE KAPSAM:
Faz3.md kapsamındaki Tauri v2 masaüstü uygulamasını (`crates/phub-desktop`), gömülü PTY terminali, canlı akış kanallarını, sistem tepsisini ve dağıtım paketlemesini (`PKGBUILD`) inşa et; paralel bağımsız alt agent'larla denetlet ve iş gerçekten %100 bitene kadar durma.

GÜVENLİK VE GIT/GITHUB KURALLARI:
1. `git rev-parse --show-toplevel` çıktısının `/home/atom13/Projeler/ProjectHub` olduğunu ve `main` dalının güncel olduğunu doğrula.
2. `feat/faz3-tauri-desktop` branch'inde çalış, anlamlı milestone commit'leri at, `.github/workflows/ci.yml` dosyasını Faz 3 (Rust + Frontend + paket kontrolü) için genişlet, `gh pr create` + `gh run watch` ile CI'ın yeşil olduğunu doğrula.

UYGULAMA KURALLARI:
1. Rust arka ucu (`src-tauri`) doğrudan `projecthub-core` crate'ini kullanır; CLI subprocess'i çağırıp metin parse etmez. Tüm Rust kodu `$rust-skills` kurallarına uymalıdır.
2. Frontend koduna başlamadan önce `$frontend-design` uyarınca 2 aşamalı tasarım planı ve `$better-colors` uyarınca OKLCH semantik token sistemi oluştur; ölçülmemiş kontrast bırakma.
3. Gömülü `portable-pty` + `xterm.js` terminalini `$control-cli` beklentilerine uygun (resize, Ctrl-C, zombi süreç bırakmama) geliştir.

PARALEL BAĞIMSIZ DENETİM VE REVİZYON DÖNGÜSÜ (ZORUNLU):
Kodlama bittiğinde Faz3.md Bölüm 8'deki 4 bağımsız alt agent'ı PARALEL başlat:
1. Rust IPC, PTY & `$rust-skills` Denetçisi
2. Tasarım, Renk Sistemi & UI Denetçisi (`$frontend-design` + `$better-colors`)
3. Gömülü Terminal, Canlı Akış & `$control-cli` Eşlik Denetçisi
4. Canlı Wayland E2E, Performans & Paketleme Denetçisi

Bulunan her kritik/orta sorunu (görsel/kontrast ve PTY hataları dahil) düzelt, etkilenen alt agent'ları ve tam test/CI paketini yeniden koştur. Tüm 4 bağımsız alt agent `PASS (0 blocker, 0 kritik/orta bulgu)` diyene ve GitHub Actions CI yeşil geçene kadar revizyon döngüsünü sürdür; ardından tur sayısını, gerçek komut çıktılarını ve PR/CI bağlantısını raporla.
```
