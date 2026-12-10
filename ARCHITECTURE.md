# Mimari Karar Kayıtları (ADR) ve Teknik Referans

Bu doküman ProjectHub'ın altında yatan kritik sistem kararlarını, alternatiflerin neden elendiğini ve Linux/Podman üzerinde donanım + GUI + izolasyon çalıştırırken karşılaşılan gerçek teknik tuzakları belgeler.

---

## ADR-001: İzolasyon Motoru Olarak Rootless Podman

- **Durum:** Kabul edildi
- **Karar:** Tek konteyner motoru olarak **rootless Podman** kullanılacak.
- **Elenen Alternatifler:**
  - *Sanal Makine (QEMU/KVM/libvirt):* GPU passthrough ve host port entegrasyonu ağır ve karmaşık; disk/RAM ayak izi yüksek.
  - *Nix / Devbox:* Saf dil paketleri için harika ancak `apt install ros-jazzy-*`, Gazebo ve tam Linux kullanıcı alanı (userland) paketleriyle doğrudan uyumlu değil.
  - *Docker Engine:* Arka planda root daemon gerektirir; rootless kurulumu ekstra adım ister ve host UID/GUI soketi eşlemesi Podman `--userns=keep-id` kadar doğal değildir.
  - *Sıfırdan Linux namespaces (`clone`/`unshare`/`overlayfs`):* Ağ yığını, imaj çekme/layer yönetimi, OCI uyumu ve rootless subuid haritalamayı sıfırdan yazmak yüksek bakım ve güvenlik maliyeti doğurur.
- **Sonuçlar:**
  - Daemon yoktur; konteynerler doğrudan kullanıcının kendi session'ı altında yaşar.
  - Standart OCI imajları (`ubuntu`, `archlinux`, `osrf/ros:jazzy-desktop-full`, `node`) doğrudan çalışır.
  - `--userns=keep-id` ve `--group-add keep-groups` ile X11/Wayland/DRI/PipeWire izinleri doğal olarak korunur.

---

## ADR-002: Proje Alanı ve İzole `$HOME` Ayrımı

- **Durum:** Kabul edildi
- **Problem:** Konteyner içine ana kullanıcının `/home/<user>` dizini bağlanırsa `pip install --user`, `npm`, `cargo`, `~/.ros`, `~/.gazebo`, `~/.config` ve `~/.cache` dosyaları ana bilgisayara yazılır. Proje silinse bile ana sistemde artık kalır.
- **Karar:**
  - Sadece projenin kendi klasörü konteynere `/workspace` (veya `projecthub.yaml` içindeki `workspace.container_path`) olarak bağlanır.
  - Konteyner içi `$HOME` dizini `~/.local/share/projecthub/envs/<project_id>/home` adresine bağlanır.
- **Kritik Risk — Rootless `subuid` Dosya Sahipliği Tuzağı:**
  - Konteyner içinde `--userns=keep-id` aktifken bile `sudo` / UID `0` ile ev dizinine dokunulursa veya bir araç subuid (`100000+`) sahipliğinde dosya oluşturursa, ana kullanıcı `std::fs::remove_dir_all` çağırdığında `EACCES (Permission denied)` hatası alır.
- **Çözüm:**
  - `phub clean` ve `phub delete` işlemleri izole ortam dizinini silerken `podman unshare rm -rf <env_dir>` komutunu çalıştırır. `podman unshare` kullanıcının user-namespace'ine girdiği için subuid'li tüm dosyaları sorunsuz siler.
  - Test ortamları ve Podman dışı fallback için normal `remove_dir_all` yedek mekanizma olarak tutulur.

---

## ADR-003: Kayıpsız GPU ve 3D Render Geçişi

- **Durum:** Kabul edildi
- **Donanım Sınıflandırması:**
  1. **Intel / AMD (Mesa DRI):**
     - Host üzerindeki `/dev/dri` (`card*` ve `renderD*`) aygıtları `--device /dev/dri` ile konteynere geçirilir.
     - `--group-add keep-groups` sayesinde kullanıcının host üzerindeki `video` ve `render` grup üyelikleri konteyner içine taşınır. ProjectHub bu bayrağın çalışması için Podman ile `crun` çalıştırır.
     - Konteyner içinde ilgili OpenGL/Vulkan Mesa sürücüleri kurulu olduğunda render işlemi sanallaştırma olmadan doğrudan host GPU çekirdek sürücüsü (`i915`, `xe`, `amdgpu`) üzerinden çalışır.
  2. **NVIDIA (CDI — Container Device Interface):**
     - Podman, Docker'ın `--gpus all` bayrağı yerine standart **CDI** kullanır.
     - `probe.rs` `/etc/cdi/nvidia.yaml` veya `/var/run/cdi/nvidia.yaml` dosyalarını arar; bulursa `--device nvidia.com/gpu=all` ve `--security-opt=label=disable` ekler.
     - Sistemde `/dev/nvidia0` var ama CDI YAML yoksa, `phub doctor` kullanıcıya `sudo nvidia-ctk cdi generate --output=/etc/cdi/nvidia.yaml` çalıştırmasını önerir.
- **Paylaşımlı Bellek (`--ipc=host`):**
  - Gazebo/OGRE2, OpenGL/Vulkan shared memory, PyTorch `DataLoader`, Electron/Chromium ve ROS 2 CycloneDDS/FastDDS varsayılan 64 MB `/dev/shm` limitinde çöker.
  - `ipc: host` varsayılan olarak açık tutulur (`--ipc=host`).

---

## ADR-004: GUI (X11 / XWayland / Wayland) ve Ses Geçişi

Modern Linux masaüstlerinin büyük bölümü (örneğin CachyOS/Arch üzerinde Wayland + XWayland) hem Wayland soketi (`wayland-1`) hem de XWayland soketi (`DISPLAY=:1`, `/tmp/.X11-unix/X1`) barındırır.

- **Neden İkisi Birden Bağlanmalı?**
  - Bazı modern uygulamalar (GTK4, Qt6, yeni Firefox/Electron) doğrudan Wayland ile keskin görüntü verir.
  - Gazebo Classic / Harmonic'in bazı Qt bileşenleri, RViz2, legacy OpenGL (`glxgears`) ve Python Tkinter/OpenCV pencereleri X11 (`DISPLAY`) bekler.
- **Bağlama Detayları:**
  - **X11 / XWayland:**
    - `/tmp/.X11-unix:/tmp/.X11-unix` bind mount
    - `-e DISPLAY=$DISPLAY`
    - `XAUTHORITY` veya varsayılan `~/.Xauthority` mevcutsa, etkin ekrana ait yerel kimlik bilgisi konteyner hostname’iyle eşleştirilir. İzole kopya `/run/user/<uid>/xauthority` yoluna salt okunur bağlanır ve `XAUTHORITY` bu yola ayarlanır.
  - **Wayland:**
    - `$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY` soketi konteynerdeki `/run/user/<uid>/$WAYLAND_DISPLAY` yoluna bağlanır.
    - `-e XDG_RUNTIME_DIR=/run/user/<uid>` ve `-e WAYLAND_DISPLAY=$WAYLAND_DISPLAY` atanır.
  - **Ses (PipeWire + PulseAudio uyumluluk katmanı):**
    - `$XDG_RUNTIME_DIR/pipewire-0` -> `/run/user/<uid>/pipewire-0`
    - `$XDG_RUNTIME_DIR/pulse/native` -> `/run/user/<uid>/pulse/native` + `-e PULSE_SERVER=unix:/run/user/<uid>/pulse/native`
- **Bilinen Kenar Durumu (X11 Yetki Reddi):**
  - Bazı compositor'ler `XAUTHORITY` olmadan `xhost` izni isteyebilir. `phub doctor` basit bir X11 erişim kontrolü yapar ve gerekirse `xhost +SI:localuser:$USER` bilgisini gösterir.

---

## ADR-005: Ağ ve Port Erişimi (`--network=host`)

- **Karar:** Varsayılan ağ modu `host` olarak seçilmiştir (`--network=host`).
- **Gerekçe:**
  - Geliştirici konteyner içinde `uvicorn :8000`, `vite :5173`, `postgres :5432` veya ROS 2 DDS multicast UDP keşfi çalıştırdığında ekstra `-p` port yönlendirmesi yapmadan ana makineden doğrudan erişebilmelidir.
  - Gelişmiş izolasyon isteyen projeler `projecthub.yaml` içinde `capabilities.network: isolated` diyerek Podman'ın rootless ağ yığınına (`pasta` / `slirp4netns`) geçebilir.

---

## ADR-006: Konteyner İçi Kullanıcı, UID Çakışması ve `sudo`

- **Problem:**
  - `ubuntu:24.04` ve `osrf/ros:jazzy-desktop-full` imajları UID `1000` olarak önceden tanımlanmış `ubuntu` kullanıcısı ile gelir.
  - `archlinux:latest` veya bazı minimal imajlarda UID `1000` hiç yoktur.
  - Ana kullanıcının adı (`atom13`) ve UID'si (`1000`) konteyner içinde `/etc/passwd` ile eşleşmezse `whoami`, `sudo`, Qt, ROS 2 ve bazı CLI araçları `I have no name!` hatası verir veya `/home/ubuntu` yerine `/home/atom13` bulamaz.
- **Çözüm (Bootstrap Protokolü):**
  - Konteyner oluşturulduktan sonraki ilk başlatmada `podman exec --user 0:0` ile idempotent bir POSIX `sh` bootstrap betiği çalışır:
    1. GID `<host_gid>` için `/etc/group` kaydını kontrol eder; yoksa ekler.
    2. UID `<host_uid>` için `/etc/passwd` içinde mevcut bir kullanıcı varsa adını/ev dizinini koruyacak şekilde hedef kullanıcı adı/home ile uyumlu hale getirir (veya yoksa `<host_user>` kullanıcısını UID `<host_uid>`, GID `<host_gid>`, home `/home/<host_user>` ile oluşturur).
    3. `/home/<host_user>` ve `/run/user/<host_uid>` sahipliğini doğrular.
    4. Eğer konteyner içinde `sudo` varsa `/etc/sudoers.d/99-projecthub` dosyasına `<host_user> ALL=(ALL) NOPASSWD:ALL` yazar (`chmod 0440`).
    5. Tüm işlemler bittikten sonra `/etc/.projecthub-bootstrapped` işaretçisi bırakır; sonraki açılışlarda tekrar çalışmaz.
- **Not:** İmajda `sudo` yoksa bootstrap otomatik olarak ağdan paket indirmeye çalışmaz (offline/hız güvenliği); kullanıcı isterse `phub shell --root` ile girip `sudo` kurabilir veya şablonun `setup:` listesi bunu kurar.

---

## ADR-007: Rust Workspace ve Fazlar Arası Evrim Stratejisi

- **Karar:** İlk günden `crates/projecthub-core` (kütüphane) ve `crates/phub-cli` (CLI ikili dosyası) ayrımı yapılır.
- **Neden:**
  - Faz 2'de eklenecek cihaz yönetimi, `.desktop` kısayolları ve snapshot özellikleri doğrudan `projecthub-core` modülleri olarak eklenir; CLI sadece ince bir alt komut katmanı ekler.
  - Faz 3'te eklenecek **Tauri v2** masaüstü uygulaması `crates/phub-desktop/src-tauri` altında yaşar ve `projecthub-core`'u doğrudan Rust bağımlılığı olarak çağırır. CLI'ı subprocess olarak çağırma veya çıktısını regex ile parse etme kırılganlığı oluşmaz.
