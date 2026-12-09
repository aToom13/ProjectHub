# Faz 1: Çekirdek Motor (`projecthub-core`) ve `phub` CLI (MVP)

**Hedef:** Linux üzerinde rootless Podman kullanarak donanım (GPU), GUI (X11/Wayland), ses ve host portlarına doğrudan erişebilen izole proje ortamları oluşturmak, bu ortamların içinde kabuk/uygulama çalıştırmak ve iki aşamalı (`clean` / `delete`) sıfır kalıntılı temizlik yapmak.

---

## 1. Kapsam ve Kapsam Dışı (Non-Goals)

### Faz 1'de Kesinlikle Olacaklar
- Cargo Workspace (`projecthub-core` kütüphanesi + `phub-cli` ikili dosyası)
- `projecthub.yaml` şeması, doğrulama ve atomik `registry.json` yönetimi
- Yerleşik şablonlar: `ubuntu`, `arch`, `python`, `ros2-jazzy`, `node` + özel imaj (`--image`)
- Host algılama (`probe.rs`): `/dev/dri`, NVIDIA CDI, X11, Wayland, PipeWire, PulseAudio, UID/GID
- Konteyner ilk hazırlık (bootstrap) betiği (UID/GID uyumu, izole `$HOME`, varsa `sudo` `NOPASSWD`)
- CLI komutları: `create`, `init`, `shell` (`enter`), `run`, `list` (`ls`), `status` (`info`), `stop`, `clean`, `delete` (`rm`), `templates`, `doctor`
- `CommandRunner` soyutlaması üzerinden kapsamlı mock birim/entegrasyon testleri + canlı Linux/Podman doğrulaması

### Faz 1'de Olmayacaklar (Kapsam Dışı)
- Masaüstü GUI (Tauri) → *Faz 3*
- `phub code` IDE bağlama ve `.desktop` kısayol üretimi → *Faz 2*
- Dinamik USB hotplug sihirbazı (`phub devices`) → *Faz 2*
- Konteyner snapshot/export veya Docker fallback desteği → *Faz 2 / İsteğe bağlı*
- macOS veya Windows WSL2 desteği → *Hedef dışı*

---

## 1.1. Zorunlu Agent Skill'leri (Faz 1)

Faz 1 uygulanırken görev alan agent aşağıdaki kurulu skill'leri okumalı ve kurallarına uymalıdır:

| Skill | Konum | Faz 1 Kullanım Amacı |
| :--- | :--- | :--- |
| **`$rust-skills`** | `~/.agents/skills/rust-skills/SKILL.md` | Tüm `Cargo.toml`, `projecthub-core` ve `phub-cli` kodlarında Rust 2024 / 1.100 kuralları (`own-`, `err-`, `api-`, `serde-`, `test-`, `proj-`, `lint-`). Kütüphanede `thiserror`, CLI'da `anyhow` ve `Result`/`?` zorunluluğu. |
| **`$control-cli`** | `~/.codex/skills/control-cli/SKILL.md` | `phub shell`, `phub run` (TTY vs pipe modu) ve `phub clean`/`delete` etkileşimli onay istemlerinin `tmux` veya PTY harness ile deterministik olarak test edilmesi. |

> [!TIP]
> Codex oturumunda görev verirken prompt içine `$rust-skills` ve `$control-cli` etiketlerini eklemek agent'ın ilgili kural dosyalarını doğrudan yüklemesini sağlar.

---

## 2. Veri Modelleri ve Şemalar

### 2.1. `projecthub.yaml` (Proje Kökü)

Her proje klasörünün kökünde bulunur. Proje silinmediği (`clean`) sürece ortamın yeniden kurulabilmesi için kaynak gerçeklik (source of truth) budur.

```yaml
version: 1
name: drone-sim
template: ros2-jazzy
image: docker.io/osrf/ros:jazzy-desktop-full

workspace:
  container_path: /workspace

capabilities:
  gpu: true          # /dev/dri + varsa NVIDIA CDI
  gui: true          # X11 + Wayland soketleri
  audio: true        # PipeWire + PulseAudio soketleri
  network: host      # "host" | "isolated"
  ipc: host          # "host" | "private"

devices: []          # Örn: ["/dev/ttyUSB0", "/dev/video0"]

env:
  ROS_DOMAIN_ID: "42"

setup: []            # İlk oluşturmada (veya clean sonrası yeniden kurulumda) çalışacak komutlar
```

#### Doğrulama Kuralları (`config.rs`)
1. `version`: Şu an sadece `1` desteklenir; farklı sürüm gelirse açık hata verilir.
2. `name`: Boş olamaz; maksimum 48 karakter; regex `^[a-z0-9][a-z0-9_-]*$` kuralına uymalıdır (Podman konteyner ve hostname uyumluluğu).
3. `image`: Boş olamaz, whitespace içeremez.
4. `workspace.container_path`: `/` ile başlamalıdır (mutlak yol); `/` veya `/home` olamaz (sistem dizinlerini ezmesini engeller).
5. `devices`: Her öğe `/` ile başlamalıdır. Çalıştırma sırasında hostta mevcut olmayan cihaz varsa hata yerine **açık uyarı** mı verilsin yoksa `--strict` mi olsun?
   - **Karar:** `phub shell/run` sırasında eksik cihaz için kullanıcıyı uyarır ve konteyner oluşturmayı güvenli şekilde durdurur (örn. takılmamış bir Arduino `/dev/ttyUSB0` varsa sessizce yoksaymak yerine net mesaj gösterir: *"Cihaz bulunamadı: /dev/ttyUSB0. USB kablosunu takın veya projecthub.yaml içinden çıkarın."*).

---

### 2.2. `registry.json` (`~/.local/share/projecthub/registry.json`)

ProjectHub tarafından oluşturulan tüm ortamların merkezi indeksi.

```json
{
  "version": 1,
  "projects": [
    {
      "id": "a1b2c3d4",
      "name": "drone-sim",
      "workspace_path": "/home/atom13/Projeler/drone-sim",
      "container_name": "phub-drone-sim-a1b2c3d4",
      "template": "ros2-jazzy",
      "created_at": "2026-12-09T22:50:00Z"
    }
  ]
}
```

#### Atomik Yazma ve Bütünlük Kuralları (`registry.rs`)
- `registry.json` asla doğrudan üzerine yazılmaz: önce aynı dizinde `registry.json.tmp.<pid>` dosyasına yazılır, `sync_all()` çağrılır ve `std::fs::rename` ile atomik olarak yer değiştirilir.
- `id`: UUID v4'ün ilk 8 hex karakteri (`a1b2c3d4`). Aynı isimde bir proje silinip yeniden açıldığında konteyner/dizin çakışmasını önler.
- **Kendi Kendini Onaran Proje Çözümleme (`resolve_project`):**
  1. Komuta `name` argümanı verildiyse `registry.json` içinden isimle aranır.
  2. `name` verilmediyse `current_dir`'den başlayarak yukarı doğru (`parent()`) `projecthub.yaml` aranır.
  3. Eğer klasörde `projecthub.yaml` var ama `registry.json`'da kaydı yoksa (örneğin kullanıcı başka bilgisayardan git clone yaptıysa), `phub shell` veya `phub init` onu otomatik kaydedebilir veya net şekilde `phub init` önerir (`phub shell` içinde `projecthub.yaml` varsa otomatik kaydetmek harika UX sağlar).

---

### 2.3. İzole Ortam Dizini Düzeni

```text
~/.local/share/projecthub/
├── registry.json
└── envs/
    └── a1b2c3d4/
        ├── home/               # Konteynerde /home/<host_user> olarak bağlanır
        └── meta.json           # Uygulanan config hash'i ve setup durumu
```

#### Drift (Konfigürasyon Kayması) Tespiti (`meta.json`)
Kullanıcı `projecthub.yaml` dosyasında sonradan `devices:` veya `capabilities.gpu:` ayarını değiştirebilir.
- Konteyner oluşturulduğunda `capabilities`, `devices`, `image`, `workspace.container_path` alanlarının deterministik bir SHA-256 hash'i `meta.json` içine kaydedilir.
- Bir sonraki `phub shell` veya `phub run` sırasında mevcut `projecthub.yaml` hash'i `meta.json` ile uyuşmuyorsa kullanıcıya net bildirim yapılır:
  > *"Uyarı: `projecthub.yaml` değişmiş (yeni cihaz/kapasite ayarı). Değişikliklerin geçerli olması için `phub clean` sonrası yeniden başlatın (izole $HOME içindeki dosya ve ortam ayarları dışında konteyner paketleri sıfırlanır)."*

---

## 3. Yerleşik Şablon Kataloğu (`templates.rs`)

| Şablon Adı | Baz İmaj | Varsayılan `env` | Varsayılan `setup` | Kullanım Amacı |
| :--- | :--- | :--- | :--- | :--- |
| `ubuntu` | `docker.io/library/ubuntu:24.04` | — | `[]` | Genel amaçlı Ubuntu geliştirme |
| `arch` | `docker.io/library/archlinux:latest` | — | `[]` | Güncel Arch Linux paketleri |
| `python` | `docker.io/library/ubuntu:24.04` | `PYTHONUNBUFFERED=1` | `apt-get update && apt-get install -y --no-install-recommends python3 python3-pip python3-venv python3-tk libgl1 libegl1` | Python + OpenGL/Tk/GUI/ML işleri |
| `ros2-jazzy` | `docker.io/osrf/ros:jazzy-desktop-full` | `ROS_DOMAIN_ID=0` | `[]` (ROS2 + RViz + Gazebo hazır gelir) | Robotik, Gazebo, RViz2 |
| `node` | `docker.io/library/node:22-bookworm` | — | `[]` | Node.js / Web projeleri |

> [!NOTE]
> `python` şablonunda `python:3.12-slim` yerine `ubuntu:24.04` tercih edilmesinin nedeni, 3D grafik ve GUI kütüphanelerinin (`libgl1`, `libegl1`, Qt, X11 bağımlılıkları) tam Ubuntu deposundan sorunsuz kurulabilmesidir.

---

## 4. `projecthub-core` Modül Tasarımı ve Kontratları

### 4.1. `runner.rs` — Komut Soyutlaması

```rust
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait CommandRunner: Send + Sync {
    /// Çıktıyı yakalayan sessiz komutlar için (`podman inspect`, `podman ps`, `podman version`)
    fn run_capture(&self, program: &str, args: &[String]) -> Result<CommandOutput, CoreError>;

    /// Kullanıcının TTY/stdio gördüğü komutlar için (`podman pull`, `podman exec -it`, `setup`)
    fn run_streaming(&self, program: &str, args: &[String]) -> Result<i32, CoreError>;
}
```

Bu trait sayesinde `lifecycle.rs` içindeki tüm senaryolar gerçek Podman olmadan `MockCommandRunner` ile test edilebilir.

### 4.2. `probe.rs` — Host Ortam Algılama

`HostEnvironment::detect()` sistemden aşağıdaki bilgileri toplar (ancak `HostEnvironment` struct'ı public alanlara sahip olduğu için birim testlerinde sahte ortam oluşturulabilir):

```rust
pub struct HostEnvironment {
    pub uid: u32,
    pub gid: u32,
    pub username: String,
    pub dri_available: bool,              // Path::new("/dev/dri").exists()
    pub nvidia_cdi_available: bool,       // /etc/cdi/nvidia.yaml || /var/run/cdi/nvidia.yaml
    pub nvidia_gpu_detected: bool,        // /dev/nvidia0 exists
    pub display: Option<String>,          // env::var("DISPLAY")
    pub x11_socket_dir_exists: bool,      // /tmp/.X11-unix exists
    pub xauthority: Option<PathBuf>,      // env::var("XAUTHORITY") if exists
    pub wayland_display: Option<String>,  // env::var("WAYLAND_DISPLAY")
    pub xdg_runtime_dir: Option<PathBuf>, // env::var("XDG_RUNTIME_DIR")
    pub pipewire_socket: Option<PathBuf>, // <xdg_runtime>/pipewire-0 if exists
    pub pulse_socket: Option<PathBuf>,    // <xdg_runtime>/pulse/native if exists
    pub term: Option<String>,
    pub colorterm: Option<String>,
}
```

### 4.3. `podman_spec.rs` — Konteyner Oluşturma Bayrakları

`build_create_args(config, entry, host, isolated_home) -> Vec<String>` fonksiyonunun üreteceği deterministik bayraklar:

1. **Temel Kimlik ve Etiketler:**
   - `create`
   - `--name`, `<entry.container_name>`
   - `--hostname`, `phub-<config.name>`
   - `--label`, `managed-by=projecthub`
   - `--label`, `projecthub.id=<entry.id>`
   - `--label`, `projecthub.name=<config.name>`
2. **Kullanıcı İzinleri ve Güvenlik:**
   - `--userns=keep-id`
   - `--group-add=keep-groups`
   - `--security-opt`, `label=disable`
3. **Ağ ve Paylaşımlı Bellek:**
   - `NetworkMode::Host` → `--network=host`
   - `IpcMode::Host` → `--ipc=host` (yoksa `--shm-size=2g`)
4. **Klasör Bağlantıları (Mounts):**
   - `-v`, `<workspace_path>:<container_path>`
   - `-v`, `<isolated_home>:/home/<username>`
   - `-w`, `<container_path>`
5. **GPU (`capabilities.gpu`):**
   - `dri_available` → `--device`, `/dev/dri`
   - `nvidia_cdi_available` → `--device`, `nvidia.com/gpu=all`
6. **GUI (`capabilities.gui`):**
   - X11: `x11_socket_dir_exists && display.is_some()` → `-v`, `/tmp/.X11-unix:/tmp/.X11-unix`, `-e`, `DISPLAY=<display>`
   - Xauthority varsa → `-v`, `<xauth>:/run/user/<uid>/xauthority:ro`, `-e`, `XAUTHORITY=/run/user/<uid>/xauthority`
   - Wayland: `wayland_display && xdg_runtime_dir` → `-v`, `<xdg>/<wayland>:/run/user/<uid>/<wayland>`, `-e`, `XDG_RUNTIME_DIR=/run/user/<uid>`, `-e`, `WAYLAND_DISPLAY=<wayland>`
7. **Ses (`capabilities.audio`):**
   - PipeWire varsa → `-v`, `<pipewire>:/run/user/<uid>/pipewire-0`
   - PulseAudio varsa → `-v`, `<pulse>:/run/user/<uid>/pulse/native`, `-e`, `PULSE_SERVER=unix:/run/user/<uid>/pulse/native`
8. **Ekstra Cihazlar (`config.devices`):**
   - Her cihaz için `--device`, `<dev>`
9. **Ortam Değişkenleri:**
   - `HOME=/home/<username>`
   - `USER=<username>`
   - `PHUB_PROJECT=<config.name>`
   - `config.env` içindeki tüm `KEY=VALUE` çiftleri
10. **Giriş Noktası (Sleep Loop):**
    - `--entrypoint`, `/bin/sh`
    - `<config.image>`
    - `-c`, `trap 'exit 0' TERM INT; while :; do sleep 3600 & wait $!; done`
    *(Not: `trap` + `wait` kullanılması sayesinde `podman stop` komutu 10 saniye beklemeden 100 ms içinde konteyneri durdurur!)*

---

### 4.4. Konteyner İlk Hazırlık (Bootstrap Protokolü)

Konteyner ilk kez `podman start` edildikten sonra `/etc/.projecthub-bootstrapped` dosyası yoksa UID `0` olarak çalıştırılan idempotent POSIX `sh` betiği:

1. `/etc/group` içinde GID `<gid>` yoksa `phubgroup:x:<gid>:` satırını ekler (veya `groupadd` kullanır).
2. `/etc/passwd` içinde UID `<uid>` ile mevcut satırı kontrol eder:
   - Eğer başka bir isimle (örneğin `ubuntu:x:1000:1000:...`) kayıtlıysa, `/etc/passwd` ve `/etc/shadow` içinde mevcut satırı koruyup kullanıcı adını `<username>` ve home yolunu `/home/<username>` olarak günceller (veya `usermod` varsa `usermod -l <username> -d /home/<username>` kullanır).
   - Eğer UID `<uid>` hiç yoksa `/etc/passwd` içine `<username>:x:<uid>:<gid>::/home/<username>:/bin/bash` (veya `/bin/sh`) ekler.
3. `/home/<username>` ve `/run/user/<uid>` dizinlerinin `chown <uid>:<gid>` ile sahipliğini güvenceye alır.
4. `command -v sudo` varsa `/etc/sudoers.d/99-projecthub` dosyasına `<username> ALL=(ALL) NOPASSWD:ALL` yazar (`chmod 0440`).
5. `touch /etc/.projecthub-bootstrapped`.

Bundan sonra `config.setup` listesindeki her komut sırayla `podman exec --user <uid>:<gid>` (veya kullanıcı isterse komut içinde `sudo`) ile çalıştırılır. Eğer `setup` başarısız olursa bir sonraki `phub shell` denemesinde yarım kalmaması için `meta.json` içine `setup_completed: false` yazılır.

---

## 5. CLI Komutları Detay Şartnamesi (`phub-cli`)

| Komut | Argüman & Bayraklar | Davranış |
| :--- | :--- | :--- |
| `phub create` | `<name> [--path <dir>] [--template <tpl>] [--image <img_ref>] [--no-start]` | Yeni klasör (`./<name>` veya `--path`), `projecthub.yaml`, `envs/<id>/home` ve registry kaydı oluşturur. `--no-start` verilmezse imajı hazırlar, konteyneri başlatır ve `setup` çalıştırır. |
| `phub init` | `[--name <name>] [--template <tpl>] [--image <img_ref>] [--start]` | Mevcut çalışma dizininde (`cwd`) `projecthub.yaml` oluşturur ve registry'e kaydeder. |
| `phub shell` (alias: `enter`) | `[name] [--root]` | Konteyneri gerekirse oluşturur/başlatır; `/bin/bash` (yoksa `/bin/sh`) ile etkileşimli kabuk açar. İsteğe bağlı `PS1` içine `[phub:<name>]` öneki enjekte eder. |
| `phub run` | `[name] [--root] [--] <command...>` | Konteyneri gerekirse başlatır; verilen komutu içeride çalıştırır (TTY algılamalı) ve iç komutun çıkış kodunu aynen döndürür. |
| `phub list` (alias: `ls`) | `[--json]` | Kayıtlı tüm projeleri, şablon/imaj bilgisini, konteyner durumunu (`running`, `exited`, `not-created`) ve izole `$HOME` disk kullanımını tablo olarak basar. |
| `phub status` (alias: `info`) | `[name]` | Tek bir projenin ayrıntılı durumunu (workspace yolu, konteyner ID, bağlı GPU/GUI/ses/cihazlar, drift durumu) gösterir. |
| `phub stop` | `[name]` | Çalışan konteyneri durdurur (kurulan paketler ve izole `$HOME` korunur). |
| `phub clean` | `[name] [--yes]` | **1. Aşama Silme:** Konteyneri (`podman rm -f`) ve `envs/<id>/` dizinini (`podman unshare rm -rf`) tamamen siler. **Proje kodları ve `projecthub.yaml` korunur.** |
| `phub delete` (alias: `rm`) | `[name] [--yes]` | **2. Aşama Silme:** Önce `clean` yapar, ardından registry kaydını siler ve proje klasörünü (`workspace_path`) diskten kaldırır. `--yes` yoksa proje adını yazdırarak onay alır. |
| `phub templates` | `—` | Yerleşik şablonları ve hedef imajlarını listeler. |
| `phub doctor` | `—` | Podman sürümü, rootless durumu, `subuid`/`subgid`, `/dev/dri`, NVIDIA CDI, X11, Wayland, PipeWire/PulseAudio kontrollerini çalıştırır ve sorun varsa çözüm önerir. |

---

## 6. Test ve Doğrulama Planı

### 6.1. Otomatik Testler (`cargo test --workspace`)
1. **`config.rs` testleri:**
   - Geçerli/eksik/hatalı `projecthub.yaml` senaryoları
   - Varsayılan `capabilities` alanlarının doğru dolması
   - Geçersiz proje adı ve yasak `container_path` (`/`, `/home`) reddi
2. **`podman_spec.rs` testleri:**
   - Intel/AMD DRI + Wayland + X11 + PipeWire aktifken oluşan tam argüman listesi
   - NVIDIA CDI aktifken `--device nvidia.com/gpu=all` üretimi
   - `capabilities.gpu=false`, `gui=false`, `network=isolated` kapalıyken ilgili bayrakların üretilmemesi
   - Ana `$HOME`'un değil yalnızca izole `$HOME`'un mount edildiğinin doğrulanması
3. **`registry.rs` testleri:**
   - `tempfile` içinde atomik kayıt ekleme/silme
   - Alt klasörlerden yukarı doğru `projecthub.yaml` çözümleme
4. **`lifecycle.rs` entegrasyon testleri (`MockCommandRunner`):**
   - `create` → `podman image exists`, `podman create`, `podman start`, `bootstrap`, `setup` çağrı sırası doğrulaması
   - `clean` → `podman rm -f` ve `podman unshare rm -rf` çağrıldığı, proje kaynak dosyalarının dokunulmadan kaldığı doğrulaması
   - `delete` → hem ortamın hem kaynak klasörün hem registry kaydının silindiği doğrulaması

### 6.2. Canlı Sistem Doğrulama Senaryoları (CachyOS + Podman 6.2.1)
1. `cargo run -p phub-cli -- doctor` çalıştırılıp tüm host algılamalarının `OK` verdiği doğrulanır.
2. Sistemde halihazırda mevcut olan `docker.io/osrf/ros:jazzy-desktop-full` ile bir test projesi oluşturulur:
   - `phub run -- id` çıktısının `uid=1000(atom13)` olduğu doğrulanır.
   - `phub run -- env | grep -E 'HOME|DISPLAY|WAYLAND'` ile izole `$HOME` ve ekran soketlerinin geçtiği doğrulanır.
   - `phub run -- ls -la /dev/dri` ile GPU render node'unun içeride görünür olduğu doğrulanır.
   - `phub run -- python3 -c "import http.server..."` veya port dinleyen basit bir sunucuya ana makineden `localhost` üzerinden erişildiği doğrulanır.
   - Bir GUI/3D kontrolü (ör. `ros2` veya `glxinfo` / `rviz2`) ile pencere açılışının ve donanım hızlandırmanın çalıştığı doğrulanır.
3. `phub clean --yes` çalıştırılıp konteynerin (`podman ps -a`) ve `~/.local/share/projecthub/envs/<id>` klasörünün yok olduğu, test proje dosyalarının korunduğu doğrulanır.
4. `phub delete --yes` çalıştırılıp proje klasörü ve `registry.json` kaydının tamamen silindiği doğrulanır.
5. **`$control-cli` Etkileşimli Harness Doğrulaması:** `tmux` veya PTY betiği üzerinden:
   - `phub shell` ile etkileşimli kabuğa girilip komut çalıştırıldığı, `Ctrl-C` ve `exit` ile temiz çıkıldığı,
   - `phub clean` (onaysız varsayılan iptal vs `y` onayı) ve `phub delete` (yanlış proje adı girilince iptal vs doğru adla silme) istemlerinin beklendiği gibi çalıştığı doğrulanır.

---

## 7. Faz 1 Tamamlanma Tanımı (Definition of Done)

Faz 1 şu koşulların tümü sağlandığında tamamlanmış sayılır:
- [ ] Tüm Rust kodu `$rust-skills` kurallarına (`own-`, `err-`, `api-`, `lint-`, `test-`) uygun şekilde yazılmış ve gözden geçirilmiştir.
- [ ] `cargo check --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` sıfır uyarıyla geçer.
- [ ] `cargo test --workspace` tüm birim ve mock yaşam döngüsü testlerini geçirir.
- [ ] `phub doctor`, `phub create`, `phub shell`, `phub run`, `phub clean`, `phub delete` gerçek sistemde (`$control-cli` PTY doğrulaması dahil) uçtan uca doğrulanmıştır.
- [ ] Ana kullanıcının `$HOME` dizininde ProjectHub kaynaklı (`~/.local/share/projecthub` kayıtları dışında) hiçbir proje içi paket/cache sızıntısı oluşmadığı kanıtlanmıştır.
