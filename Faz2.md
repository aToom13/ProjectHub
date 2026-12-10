# Faz 2: Geliştirici Deneyimi, Donanım Yönetimi ve Tekrar Üretilebilirlik

**Hedef:** Faz 1'deki sağlam CLI ve çekirdek motor üzerine; günlük geliştirmeyi hızlandıran IDE/editör entegrasyonlarını, `.desktop` uygulama kısayolu üretimini, kararlı USB/seri port yönetimini, `Containerfile` + snapshot ile tekrar üretilebilirliği ve yan servis (sidecar) orkestrasyonunu eklemek.

**Ön Koşul:** Faz 1 tamamlanmış ve `projecthub-core` API'si kararlı hale gelmiş olmalıdır.

---

## 1. Kapsam ve Kapsam Dışı (Non-Goals)

### Faz 2'de Eklenecek Yetenekler
1. **IDE / Editör Entegrasyonu:** `phub code` ve proje içi `.vscode/settings.json` / terminal profili üretimi.
2. **Masaüstü Uygulama Dışa Aktarımı (`.desktop` Export):** Konteyner içindeki GUI uygulamalarını (Gazebo, RViz2, KiCad, Blender vb.) ana masaüstü uygulama menüsüne ekleme ve `clean`/`delete` ile iz bırakmadan silme.
3. **USB & Seri Port Keşfi (`phub devices`):** `/dev/serial/by-id`, `/dev/video*` ve sysfs USB taraması; cihazları `projecthub.yaml`'a güvenli bağlama.
4. **`Containerfile` Build Desteği & Snapshot/Export:** Tekrar üretilebilir imaj derleme (`podman build`), anlık görüntü (`phub snapshot`) ve taşınabilir yedek (`phub export` / `import`).
5. **Yan Servisler (Sidecar Services / Pod Mimarisi):** Proje ortamıyla aynı ağda çalışan izole Postgres/Redis/MQTT servisleri (`podman pod`) ve toplu temizlik.
6. **Kullanıcı Şablonları & Yapılandırma Yenileme (`phub apply`):** `~/.config/projecthub/templates/` desteği ve `projecthub.yaml` değişikliklerini mevcut izole `$HOME`'u koruyarak uygulama.

### Faz 2'de Olmayacaklar
- Tauri grafiksel masaüstü uygulaması → *Faz 3*
- Uzak sunucu / bulut senkronizasyonu → *Plan dışı*

---

## 1.1. Zorunlu Agent Skill'leri (Faz 2)

| Skill | Konum | Faz 2 Kullanım Amacı |
| :--- | :--- | :--- |
| **`$rust-skills`** | `~/.agents/skills/rust-skills/SKILL.md` | Yeni `projecthub-core` modülleri (`devices.rs`, `ide.rs`, `desktop_export.rs`, `services.rs`) ve `ratatui` tabanlı `phub tui` geliştirilirken sahiplik, hata yönetimi, trait tasarımı ve performans kuralları. |
| **`$control-cli`** | `~/.codex/skills/control-cli/SKILL.md` | `phub tui` ekran düzeni, klavye navigasyonu, terminal yeniden boyutlandırma (`resize`), `Ctrl-C`/`Esc` kesmeleri ve `phub apply` / `phub devices` etkileşimli akışlarının `tmux`/PTY harness ile test edilmesi. |

---

## 2. Özellik 1: Yapılandırma Güncelleme (`phub apply`) ve `Containerfile` Desteği

### 2.1. `phub apply [name]`
Faz 1'de `projecthub.yaml` değiştirildiğinde (örneğin yeni bir `device` veya `env` eklendiğinde) kullanıcıya `phub clean` uyarısı veriliyordu. Ancak `phub clean` izole `$HOME`'u da siler. Faz 2'de:
- `phub apply` **yalnızca konteyneri** yeniden oluşturur (`podman rm -f <container>` + `podman create ...`), ancak `~/.local/share/projecthub/envs/<id>/home` dizinini **korur**.
- Böylece kullanıcının pip/npm/ROS workspace/config dosyaları kaybolmadan yeni USB cihazı, yeni GPU ayarı veya port modu konteynere uygulanır.
- *Dikkat (Bilinen Kısıt):* `apt`/`pacman` ile konteyner katmanına elle kurulmuş sistem paketleri konteyner yeniden yaratıldığında sıfırlanacağı için `phub apply` öncesi kullanıcıya net uyarı gösterilir ve paketlerin `setup:` veya `Containerfile` içinde tutulması önerilir.

### 2.2. `Containerfile` Tabanlı Projeler (`build:` Alanı)
Elle `setup:` satırları yerine kalıcı imaj katmanları isteyen projeler için `projecthub.yaml` genişletilir:

```yaml
version: 1
name: perception-stack
build:
  context: .
  containerfile: Containerfile
  args:
    ROS_DISTRO: jazzy
```

- `image` ve `build` alanlarının aynı anda verilmesi doğrulama (`config.rs`) aşamasında reddedilir (tek kaynak gerçeklik).
- `build` tanımlıysa `projecthub-core`:
  - `Containerfile` + `build.args` için içerik hash'i hesaplar (`meta.json` içinde `build_hash` olarak tutar).
  - İmajı `localhost/phub-build-<id>:latest` etiketiyle `podman build` kullanarak derler.
  - `phub clean` veya `phub delete` çalıştırıldığında bu yerel build imajı da (`podman rmi`) isteğe bağlı veya otomatik temizlenir (yetim katman/disk şişmesini önlemek için `delete` her zaman imajı siler, `clean` `--prune-image` bayrağıyla siler).

---

## 3. Özellik 2: IDE ve Editör Entegrasyonu (`phub code`)

Rootless Podman ile VS Code / Cursor / Neovim entegrasyonunda iki gerçekçi yaklaşım vardır:

### 3.1. Hızlı ve Kırılmasız Yol (Varsayılan): Host Editörü + Konteyner Terminali
Proje dosyaları zaten host diskinde bulunduğu için host üzerindeki VS Code / Cursor / Zed / Neovim dosyaları sıfır gecikmeyle düzenler. Tek eksik **entegre terminal ve araç zinciridir**.
- `phub code [name] [--editor code|cursor|zed|nvim]` komutu:
  1. Ortamın çalışır durumda olmasını sağlar (`ensure_running`).
  2. İstenirse proje kökünde `.vscode/settings.json` içine (mevcut ayarları bozmadan merge ederek) `"ProjectHub (<name>)"` terminal profilini ekler:
     ```json
     {
       "terminal.integrated.profiles.linux": {
         "ProjectHub": {
           "path": "phub",
           "args": ["shell", "<name>"]
         }
       },
       "terminal.integrated.defaultProfile.linux": "ProjectHub"
     }
     ```
  3. Editörü proje klasöründe başlatır.

### 3.2. Tam Konteyner İçi LSP / DevContainer Köprüsü (`--inside` / `phub lsp-shim`)
C++ / ROS 2 / Python LSP (clangd, pyright, pylsp) konteyner içindeki sistem kütüphanelerini (`/opt/ros/jazzy/include`) görmek zorundadır.
- **Tasarım:** Kullanıcı için her proje adına ince bir wrapper betiği üretilebilir (`~/.local/share/projecthub/envs/<id>/bin/clangd` → `exec phub run <id> -- clangd "$@"`), ya da `--attach-podman` modu ile rootless Podman socket (`$XDG_RUNTIME_DIR/podman/podman.sock`) etkinleştirilip VS Code Dev Containers ile bağlanabilir.
- Bu yaklaşım Faz 2'de `crates/projecthub-core/src/ide.rs` modülünde uygulanacaktır.

---

## 4. Özellik 3: Masaüstü Uygulama Dışa Aktarımı (`phub export-app`)

Kullanıcı konteyner içine bir GUI uygulaması (ör. Gazebo, RViz2, KiCad, Blender, Matplotlib aracı) kurduğunda bunu terminal açmadan doğrudan masaüstü uygulama başlatıcısından (KDE/GNOME/Rofi/Wofi) çalıştırabilmelidir.

### 4.1. Komutlar
- `phub export-app [project] --bin <komut> [--label "Gazebo Sim"] [--icon <yol>]`
- `phub unexport-app [project] <app-name>`
- `phub exported-apps [project]`

### 4.2. Çalışma Mekanizması ve İz Bırakmama Garantisi
1. Konteyner içinde `<komut>` varlığı kontrol edilir (`podman exec ... which <komut>`).
2. İkon belirtildiyse veya konteyner içindeki `/usr/share/icons` / `/usr/share/pixmaps` içinden bulunursa, `~/.local/share/projecthub/envs/<id>/icons/` altına kopyalanır.
3. `~/.local/share/applications/phub-<id>-<app>.desktop` dosyası oluşturulur:
   ```ini
   [Desktop Entry]
   Version=1.0
   Type=Application
   Name=Gazebo Sim (drone-sim)
   Exec=/path/to/phub run drone-sim -- gz sim
   Icon=/home/atom13/.local/share/projecthub/envs/a1b2c3d4/icons/gazebo.png
   Terminal=false
   Categories=Development;Science;
   X-ProjectHub-Id=a1b2c3d4
   ```
4. Oluşturulan `.desktop` yolları `envs/<id>/exports.json` dosyasında kaydedilir.
5. **Temizlik Garantisi:** `phub clean` veya `phub delete` çalıştırıldığında `exports.json` içindeki tüm `.desktop` dosyaları ve ikonlar **otomatik olarak silinir** (`update-desktop-database` varsa tetiklenir).

---

## 5. Özellik 4: Donanım ve USB / Seri Port Yöneticisi (`phub devices`)

Robotik (LIDAR, IMU, Arduino, STM32, RealSense kamera) ve gömülü geliştirme için cihaz yollarının yönetimi kritik öneme sahiptir.

### 5.1. Cihaz Keşfi (`phub devices scan`)
Harici `lsusb` bağımlılığı olmadan doğrudan Linux `/sys` ve `/dev` hiyerarşisini okuyarak (`crates/projecthub-core/src/devices.rs`):
- `/dev/serial/by-id/*` → Kararlı seri port yolları + gerçek `/dev/ttyUSB*` / `/dev/ttyACM*` hedefleri + `sysfs` `manufacturer` / `product` / `idVendor:idProduct` bilgileri.
- `/dev/video*` → V4L2 kamera cihazları + `/sys/class/video4linux/*/name`.
- `/dev/input/js*` & `/dev/hidraw*` → Oyun kumandası / joystick / özel HID donanımları.
- `/dev/bus/usb/*/*` → Ham USB cihaz listesi.

> [!IMPORTANT]
> **Mühendislik Gerçeği (Hotplug Sınırı):** Linux rootless OCI konteynerlerde (`runc`/`crun` + user namespace) konteyner çalışırken yeni takılan bir USB aygıt düğümünü (`mknod`) ana makine dışından çalışan konteynere sıfır kesintiyle eklemek çekirdek/izin sınırlarına takılır.
> Bu nedenle `phub devices attach` şunu yapar:
> 1. Kararlı `/dev/serial/by-id/...` yolunu `projecthub.yaml` `devices:` listesine yazar.
> 2. Kullanıcıya tek adımla `phub apply` ile konteyneri yenilemeyi önerir (izole `$HOME` korunur).
> 3. Sık tak-çıkar yapılan ham USB geliştirme için ise kullanıcı isterse `capabilities.usb_bus: true` seçeneğiyle `/dev/bus/usb` geçişini açabilir (libusb tabanlı araçlar için hotplug çalışır).

---

## 6. Özellik 5: Snapshot, Taşınabilirlik ve Yan Servisler

### 6.1. Snapshot & Export / Import
- `phub snapshot [name] [--tag <etiket>]`:
  - `podman commit` ile konteynerin o anki tüm kurulu sistem paketlerini içeren bir imaj katmanı alır ve `projecthub.yaml` içindeki `image` referansını günceller (veya ayrı bir snapshot listesinde saklar).
- `phub export [name] --output <dosya.phub.tar.zst>`:
  - `projecthub.yaml` + imaj (`podman save`) + izole `$HOME` (`podman unshare tar ...`) tek arşivde paketler.
- `phub import <dosya.phub.tar.zst> --path <hedef>`:
  - Yeni makinede veya yedekten ortamı sıfır kayıpla geri yükler.

### 6.2. Yan Servisler (Sidecars — `podman pod`)
Proje içinde doğrudan `apt install postgresql` kurmak yerine temiz yan servis çalıştırmak isteyenler için `projecthub.yaml` içinde opsiyonel `services:` bloğu:

```yaml
services:
  postgres:
    image: docker.io/library/postgres:16-alpine
    env:
      POSTGRES_PASSWORD: dev
    data_volume: true   # envs/<id>/volumes/postgres altında tutulur, clean ile silinir!
  redis:
    image: docker.io/library/redis:7-alpine
```

- `services` tanımlandığında `projecthub-core` tek konteyner yerine bir **Podman Pod (`phub-pod-<id>`)** oluşturur (`--network=host` veya izole pod ağı).
- Ana proje konteyneri ve yan servisler aynı pod içinde olduğu için ana ortamdan `localhost:5432` ve `localhost:6379` üzerinden doğrudan konuşurlar.
- Servislerin veri klasörleri `envs/<id>/volumes/<service>` altında yaşar; **`phub clean` tüm pod'u, servisleri ve veritabanı verilerini tek komutla siler**.

---

## 7. Kullanıcı Şablonları ve Terminal Arayüzü (TUI)

- **Özel Şablonlar:** `~/.config/projecthub/templates/<ad>.yaml` dosyaları `phub templates` çıktısında otomatik görünür ve `phub create --template <ad>` ile kullanılır.
- **Hafif TUI (`phub tui` — Opsiyonel alt komut):** SSH üzerinden veya terminalde projeleri hızlıca görüp tek tuşla `shell` / `stop` / `clean` yapmak için `ratatui` tabanlı hafif TUI (`projecthub-core` servislerini kullanır).

---

## 8. Faz 2 Test ve Doğrulama Planı

1. **Birim Testleri:**
   - `devices.rs`: Sahte `/sys` ve `/dev/serial/by-id` ağacı üzerinde deterministik USB cihaz çözümleme testleri.
   - `desktop_export.rs`: `.desktop` dosya üretimi, `exports.json` takibi ve `clean` sırasında `.desktop` dosyalarının tamamen silindiğinin doğrulanması.
   - `config.rs`: `build:` vs `image:` çakışma testi, `services:` şema doğrulama testleri.
2. **Canlı Entegrasyon Testleri:**
   - `Containerfile` ile özel ROS2/Python imajı build edilip `phub apply` çalıştırıldığında izole `$HOME` içindeki dosyaların korunduğunun kanıtlanması.
   - `phub export-app` ile oluşturulan `.desktop` dosyasının `phub clean` sonrası `~/.local/share/applications` içinden silindiğinin doğrulanması.
   - `services: postgres` ekli bir projede ana konteynerden `localhost:5432` bağlantısının kurulması ve `phub clean` sonrası veri klasörünün sıfır kalıntıyla silinmesi.
3. **`$control-cli` TUI & Etkileşimli CLI Doğrulaması:**
   - `phub tui` için `tmux` / PTY harness ile başlatma, yön tuşları, pencere boyutu değişimi (`resize`), çıkış/kesme sinyalleri ve bellek/donma kontrolü.

---

## 9. Faz 2 Tamamlanma Tanımı (Definition of Done)

- [ ] Yeni çekirdek modüller ve `phub tui` kodu `$rust-skills` kurallarıyla uyumludur ve `cargo clippy -- -D warnings` + `cargo test --workspace` geçer.
- [ ] `phub apply` izole `$HOME`'u koruyarak konteyner ayarlarını güncelleyebilir.
- [ ] `Containerfile` build ve `phub snapshot` / `export` / `import` akışları uçtan uca test edilmiştir.
- [ ] `phub export-app` ile eklenen tüm masaüstü kısayolları `clean` ve `delete` sonrası iz bırakmadan temizlenir.
- [ ] `phub devices scan` gerçek Linux USB/seri port cihazlarını insan okunur şekilde listeler.
- [ ] `services:` bloğu ile oluşturulan yan servisler (`postgres`/`redis`) proje temizliğinde tamamen yok olur.
- [ ] `phub tui` ve etkileşimli alt komutlar `$control-cli` PTY/tmux harness ile doğrulanmıştır.
- [ ] Aşağıdaki 4 bağımsız alt agent denetiminin tamamından `PASS` alınmış ve GitHub Actions CI yeşile dönmüştür.

---

## 10. Paralel Bağımsız Denetim, Revizyon Döngüsü ve GitHub Teslim Protokolü

Faz 2 kodu yazıldığında uygulayıcı ajan kendi çalışmasını tek başına onaylayamaz. Aşağıdaki süreç zorunludur:

### 10.1. Git & GitHub Çalışma Akışı
1. İşleme başlamadan önce `git rev-parse --show-toplevel` çıktısının `/home/atom13/Projeler/ProjectHub` olduğu ve güncel `main` dalından (`feat/faz2-dx-and-hardware`) çalışıldığı doğrulanır.
2. `.github/workflows/ci.yml` dosyası Faz 2'nin yeni crate/modül testlerini (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`) kapsayacak şekilde güncellenir.
3. `gh pr create` ile PR açılır, `gh run watch` ile CI takip edilir ve tüm denetimler geçene kadar PR birleştirilmez.

### 10.2. Paralel Bağımsız Alt Agent Denetimi
Uygulama tamamlandığında aşağıdaki **4 bağımsız alt agent** aynı anda (paralel) çalıştırılır:

1. **Alt Agent 1 — Rust Kod Kalitesi & `$rust-skills` Denetçisi:**
   - `devices.rs`, `ide.rs`, `desktop_export.rs`, `services.rs`, `build`, `snapshot` ve `phub tui` kodlarını `$rust-skills` kural ID'leriyle denetler.
   - `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` koşar; üretim kodunda `unwrap()`/`expect()` veya gereksiz `clone()` varsa dosya/satır bazlı raporlar.
2. **Alt Agent 2 — Canlı Donanım, Pod/Sidecar & Sıfır Kalıntı Denetçisi:**
   - Gerçek makinede `phub devices scan` ile `/dev/serial/by-id` ve `/dev/video*` taramasını doğrular.
   - `Containerfile` build + `phub apply` senaryosunda izole `$HOME` içindeki dosyaların korunduğunu test eder.
   - `services: postgres/redis` tanımlı bir projede `podman pod` üzerinden `localhost:5432` erişimini test eder.
   - `phub export-app` ile oluşturulan `.desktop` ve ikonların `clean`/`delete` sonrası `~/.local/share/applications` ve `~/.local/share/projecthub/envs/` altından %100 silindiğini kanıtlar.
3. **Alt Agent 3 — TUI / CLI UX & `$control-cli` PTY Denetçisi:**
   - `$control-cli` (`tmux` veya Python PTY harness) kullanarak `phub tui` açılışı, klavye navigasyonu, pencere boyutu değişimi (`resize`), `Ctrl-C`/`Esc` çıkışları ve `phub apply` uyarı akışlarını test eder.
   - `phub devices scan`, `phub exported-apps` ve hata mesajlarının okunabilirliğini değerlendirir.
4. **Alt Agent 4 — Performans, Snapshot & Kapsam Denetçisi:**
   - `phub devices scan` ve `phub tui` açılış/yenileme gecikmesini, `podman pod` durdurma süresini ve `phub export`/`import` arşiv bütünlüğünü ölçer.
   - Bozuk/eksik `Containerfile`, erişilemeyen cihaz veya çakışan `image` + `build` tanımlarını dener; Faz 3 (Tauri GUI) kapsamına taşma olmadığını doğrular.

### 10.3. Revizyon ve Bitirme Kuralı
- 4 alt agent'tan gelen tüm bulgular önceliklendirilir ve kodda düzeltilir.
- Her düzeltme turundan sonra ilgili alt agent'lar ve tam test paketi **yeniden** çalıştırılır.
- Tüm 4 bağımsız alt agent **`PASS (0 blocker, 0 kritik/orta bulgu)`** raporu verene ve GitHub Actions CI yeşil olana kadar döngü kesintisiz sürdürülür.

---

## 11. Faz 2 Başlatma Prompt'u (Hazır Şablon)

Faz 1 `main` dalına birleştirildikten sonra bir sonraki ajana doğrudan şu prompt verilebilir:

```text
$rust-skills $control-cli

Önce klasördeki README.md, ARCHITECTURE.md, Faz1.md ve Faz2.md dosyalarını eksiksiz oku ve mevcut kod tabanını incele.

GÖREV VE KAPSAM:
Yalnızca Faz2.md kapsamındaki özellikleri (`phub apply`, `Containerfile` build, `phub code`, `phub export-app`, `phub devices`, `snapshot`/`export`/`import`, `services:` pod sidecar'ları, kullanıcı şablonları ve `phub tui`) Faz 1 üzerine inşa et, paralel bağımsız alt agent'larla denetlet ve iş gerçekten %100 bitene kadar durma.
Faz3.md kapsamındaki Tauri masaüstü GUI özelliklerine kesinlikle girme.

GÜVENLİK VE GIT/GITHUB KURALLARI:
1. `git rev-parse --show-toplevel` çıktısının `/home/atom13/Projeler/ProjectHub` olduğunu ve `main` dalının güncel olduğunu doğrula.
2. `feat/faz2-dx-and-hardware` branch'inde çalış, anlamlı milestone commit'leri at, `.github/workflows/ci.yml` dosyasını güncel tut ve `gh pr create` + `gh run watch` ile GitHub Actions CI'ın yeşil olduğunu doğrula.

UYGULAMA KURALLARI:
1. Tüm Rust kodlarında `$rust-skills` kurallarını uygula (üretim kodunda `unwrap()`/`expect()` yok; core'da `thiserror`, CLI'da `anyhow`).
2. `ARCHITECTURE.md` içindeki değişmezleri bozma (`projecthub-core` tek kaynak gerçekliktir; `clean` ve `delete` sırasında `.desktop` dosyaları, ikonlar ve sidecar volume'leri sıfır kalıntıyla silinmelidir).

PARALEL BAĞIMSIZ DENETİM VE REVİZYON DÖNGÜSÜ (ZORUNLU):
Kodlama bittiğinde Faz2.md Bölüm 10'daki 4 bağımsız alt agent'ı PARALEL başlat:
1. Rust Kod Kalitesi & `$rust-skills` Denetçisi
2. Canlı Donanım, Pod/Sidecar & Sıfır Kalıntı Denetçisi
3. TUI / CLI UX & `$control-cli` PTY Denetçisi
4. Performans, Snapshot & Kapsam Denetçisi

Bulunan her kritik/orta sorunu düzelt, etkilenen alt agent'ları ve tam test paketini yeniden koştur. Tüm 4 bağımsız alt agent `PASS (0 blocker, 0 kritik/orta bulgu)` diyene ve GitHub Actions CI yeşil geçene kadar revizyon döngüsünü sürdür; ardından tur sayısını, gerçek komut çıktılarını ve PR/CI bağlantısını raporla.
```
