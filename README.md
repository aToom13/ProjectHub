# ProjectHub (`phub`)

**Linux üzerinde donanım, GPU, GUI ve ağ portlarına kayıpsız erişen; sıfır kalıntıyla silinebilen izole proje çalışma ortamları yöneticisi.**

---

## 1. Problem Tanımı ve Temel Fikir

Geliştirme yaparken (özellikle **ROS 2**, **Gazebo**, **CUDA/OpenGL/Vulkan 3D render**, **Python sistem bağımlılıkları**, **veritabanları** veya farklı Linux dağıtımlarının paketlerini gerektiren projelerde) klasik araçlar iki uçta sıkışır:

1. **Ana işletim sistemine doğrudan kurmak:** Sistem kısa sürede `apt`/`pacman`/`pip`/`npm` paketleri, `~/.cache`, `~/.ros`, `~/.local` artıkları ve kütüphane çakışmalarıyla kirlenir. Projeyi bitirip sildiğinde bile bu bağımlılıklar bilgisayarda kalır.
2. **Sanal Makine (VM) kullanmak:** İzolasyon tamdır ama GPU 3D render, USB/seri port erişimi, düşük gecikmeli ses/ekran paylaşımı ve host portları ağır sanallaştırma katmanı yüzünden verimsiz veya kurulumu zahmetlidir.

**ProjectHub** bu ikisi arasındaki boşluğu doldurur:
- Arka planda sanal makine değil **rootless Podman (OCI konteyner)** çalıştırır; çekirdek (Linux kernel) doğrudan paylaşılır.
- GPU (`/dev/dri`, NVIDIA CDI), X11/Wayland GUI pencereleri, PipeWire/PulseAudio ses, USB/seri portlar ve `localhost` portları doğrudan proje ortamına bağlanır.
- Her projenin yalnızca **kendi proje klasörü** içeri bağlanır; `$HOME` dizini ana kullanıcı ev dizininden tamamen yalıtılır.
- Projeyi sıfırladığında veya sildiğinde ana işletim sisteminde **tek bir dosya veya paket kalmaz**.

---

## 2. Değişmez Tasarım İlkeleri (Core Invariants)

Proje büyüdükçe kodun dağılmaması ve "hızlı yazılmış ama kırılgan" bir yapıya dönüşmemesi için aşağıdaki kurallar tüm fazlarda bağlayıcıdır:

1. **Çekirdek Mantık Tek Yerde Yaşar (`projecthub-core`):** CLI (`phub-cli`), ilerideki TUI ve Faz 3'teki Tauri masaüstü uygulaması asla doğrudan `podman` komutu çağırmaz veya `projecthub.yaml` parse etmez. Tüm iş mantığı `projecthub-core` crate'i içindedir.
2. **Sıfır Ana Sistem Sızıntısı (No Host Home Pollution):** Ana kullanıcının `/home/<user>` dizini konteynere **asla** bütün olarak bağlanmaz. Konteyner içi `$HOME`, `~/.local/share/projecthub/envs/<id>/home` dizinine yönlendirilir.
3. **İki Aşamalı Güvenli Yaşam Döngüsü:**
   - `clean` (ortam sıfırlama): Konteyner + izole `$HOME` silinir, **kullanıcının proje kodları ve `projecthub.yaml` dosyası korunur**.
   - `delete` (tam silme): Açık onay sonrası hem ortam hem proje klasörü tamamen silinir.
4. **Deklaratif Tekrar Üretilebilirlik:** Ortamın neye dayandığı (`image`, `capabilities`, `devices`, `env`, `setup`) proje kökündeki `projecthub.yaml` dosyasında yaşar. Ortam tamamen silinse bile `phub shell` ile aynı konfigürasyondan yeniden ayağa kalkar.
5. **Yan Etkisiz Test Edilebilirlik:** Podman ve dosya sistemi algılaması trait soyutlamaları (`CommandRunner`, `HostEnvironment`) arkasındadır. Sistemde Podman çalıştırmadan tüm argüman üretimi ve yaşam döngüsü senaryoları birim testleriyle doğrulanır.

---

## 3. Faz Yol Haritası ve Doküman Dizini

| Doküman | Kapsam | Odak |
| :--- | :--- | :--- |
| [ARCHITECTURE.md](file:///home/atom13/Projeler/ProjectHub/ARCHITECTURE.md) | Mimari Karar Kayıtları (ADR) & Linux/Podman Teknik Referansı | UID/GID, subuid temizliği, X11/Wayland, GPU DRI/CDI, ROS 2 DDS/SHM |
| [Faz1.md](file:///home/atom13/Projeler/ProjectHub/Faz1.md) | **Faz 1:** Çekirdek Motor (`projecthub-core`) & `phub` CLI MVP | Workspace, YAML şeması, bootstrap, CLI komutları, mock + canlı testler |
| [Faz2.md](file:///home/atom13/Projeler/ProjectHub/Faz2.md) | **Faz 2:** Geliştirici Deneyimi, Donanım & Tekrar Üretilebilirlik | `phub code`, `.desktop` kısayolları, USB cihaz sihirbazı, snapshot/lockfile, TUI |
| [Faz3.md](file:///home/atom13/Projeler/ProjectHub/Faz3.md) | **Faz 3:** Tauri v2 Masaüstü GUI & Paketleme | IPC kontratı, gömülü PTY terminal, canlı telemetri, system tray, dağıtım |

---

## 4. Hedef Klasör Yapısı (Faz 1 Sonunda)

```text
ProjectHub/
├── Cargo.toml                  # Cargo workspace kök tanımı
├── README.md                   # Proje özeti ve yol haritası
├── ARCHITECTURE.md             # ADR'ler ve düşük seviye Linux/Podman detayları
├── Faz1.md                     # Faz 1 ayrıntılı mühendislik şartnamesi
├── Faz2.md                     # Faz 2 ayrıntılı mühendislik şartnamesi
├── Faz3.md                     # Faz 3 ayrıntılı mühendislik şartnamesi
└── crates/
    ├── projecthub-core/        # Çekirdek kütüphane (Faz 1, 2, 3 ortak motor)
    │   ├── Cargo.toml
    │   └── src/
    │       ├── lib.rs
    │       ├── error.rs
    │       ├── config.rs
    │       ├── templates.rs
    │       ├── registry.rs
    │       ├── probe.rs
    │       ├── podman_spec.rs
    │       ├── runner.rs
    │       └── lifecycle.rs
    └── phub-cli/               # Komut satırı arayüzü (`phub`)
        ├── Cargo.toml
        └── src/
            └── main.rs
```

## 5. Çalıştırma

Linux, rootless Podman, `crun` ve Rust 1.100 gerekir. Podman, host cihazlarına
erişim için ek kullanıcı gruplarını `crun` ile korur.

```sh
cargo install --path crates/phub-cli --locked
phub doctor
phub create drone-sim --template ros2-jazzy
phub shell drone-sim
phub run drone-sim -- ros2 pkg list
phub list
```

`--image` ile şablonun taban imajı değiştirilirse şablona özgü kurulum
komutları atlanır.

Mevcut bir proje dizinini kaydetmek için o dizinde `phub init` çalıştırın.
`phub clean` konteyneri ve izole ev dizinini siler, proje dosyalarını korur.
`phub delete` proje klasörünü de kaldırır. Podman imaj önbelleği
projeler arasında paylaşılır.

Varsayılan kayıt dizini `~/.local/share/projecthub` yoludur. Ayrı bir
kayıt dizini için `PROJECTHUB_DATA_DIR` değişkenine mutlak bir yol verin.

## 6. Faz 2 komutları

```sh
phub devices scan
phub devices attach drone-sim /dev/video0
phub apply drone-sim
phub code drone-sim --editor code --terminal-profile
phub lsp-shim drone-sim --bin clangd
phub export-app drone-sim --bin rviz2 --label 'RViz 2'
phub exported-apps drone-sim
phub unexport-app drone-sim rviz2
phub tui
```

TUI'yi kaynak koddan `cargo run --locked -p phub-cli -- tui` ile açın.
`n` yeni proje oluşturur, `i` mevcut klasörü kaydeder veya seçili projenin
terminal ayarlarını açar. Ubuntu, Arch, Debian ve Alpine profilleri,
hazır şablonlar, yerel Podman imajları ve özel OCI imajları gösterilir.
Raspberry Pi OS için ARM ana sistemle uyumlu bir OCI imajı girin.

OS profili seçildiğinde Python ve Node.js sürümleri, ROS 2 sürümü ve paket
grubu ile Git, editörler ve derleme araçları gibi yazılımlar seçilebilir.
İlk başlatmada yazılımlar konteynere kurulur. Uyumlu seçenekler seçilen
OS ve mimariye göre değişir. ROS 1 Noetic için ömrünü tamamlamış
`ros-noetic` ve `ros-noetic-full` imaj şablonları bulunur.

Kayıt sırasında **Integrated**, **Foot** veya **Kitty** terminali ve
**Auto**, **Bash**, **Fish** veya **POSIX sh** kabuğu seçilebilir.
Ayarlar yerelde saklanır ve yeni kabuklara uygulanır. Foot ve Kitty ana
sistemde kurulu olmalıdır. Fish veya Bash eksikse desteklenen APT, APK
veya Arch imajlarında ilk açılışta kurulur.

Normal proje kabuğunda `phub sudo`, konteynerdeki yerel sudo ile root kabuğu açar.
Desteklenen imajlarda eksik sudo ilk açılışta kurulur. Özel imajlarda
`/usr/bin/sudo` hazır olmalıdır.
`phub sudo apt install git` gibi komutlar doğrudan konteyner içinde çalışır.
İsteğe bağlı root parolası kayıt adımında girilir ve korumalı kabuk açılırken
konteynerin sudo isteminde istenir. Çalışan projede değişiklik hemen geçerli
olur. Duran projeyi yeni parolayla arşivlemeden önce bir kez açın.
Arşivler konteynerin `/etc/shadow` parola karmalarını içerebilir.

`Enter` projeyi açar, `F2` veya `phub tui` kabuğu açık tutarak listeye döner.
`phub switch PROJE` aynı TUI içindeki açık kabuklar arasında geçer.
Bash ve Fish'te `Tab` komutları ve kabuk açılırken kayıtlı proje adlarını tamamlar.
`phub close` kabuğu kapatır. Proje kabuğundan çalıştırılan `phub stop` onay ister.
`Shift+PageUp/PageDown` kabuk geçmişini kaydırır. TUI, bracketed paste
desteği olmayan kabuklarda tek seferde en fazla 1 KiB yapıştırır.

`c` proje dosyalarını koruyarak ortamı temizler. `d`, proje adını doğruladıktan
sonra proje klasörünü ve ortamı tamamen siler. TUI, durdurma, temizleme ve
silmeyi başlatmadan önce o oturumdaki gömülü proje kabuklarını kapatır. Liste yaklaşık iki
saniyede bir yenilenir, `r` tuşuyla hemen yenilenebilir.

İlk etkileşimli kabuk, desteklenen imajlara Fastfetch kurmayı dener.
AMD64 ve ARM64 glibc imajları için ProjectHub doğrulanmış sürümü
`curl` ve `tar` ile indirip önbelleğe alır. Alpine'da `apk` kullanır.
Ağ veya paket erişimi yoksa kabuk açılmaya devam eder.

`apply` izole ev dizinini ve servis verilerini korur. `setup` veya
`Containerfile` dışında elle kurulan sistem paketleri yeniden oluşturulan
konteynerde sıfırlanır. `devices detach` kayıtlı yolu cihaz takılı değilken
de kaldırabilir. `capabilities.usb_bus: true` ham USB veri yolunu bağlar.
Cihaz değişikliklerinde önceki `projecthub.yaml` aynı dizinde korunur.
`--terminal-profile` mevcut VS Code ayarlarını değiştirirse önceki
`settings.json` da korunur. Komut önceki dosyanın yolunu bildirir.
ProjectHub bu dosyaları `Containerfile` derleme girdilerinden hariç tutar.

Eski bir proje `workspace.container_path` için `/root`, `/opt/ros`,
`/var/lib`, `/var/cache`, `/var/run` veya bunlarla çakışan bir yol
kullanıyorsa hedefi `/workspace` olarak değiştirip `phub apply` çalıştırın.

`projecthub.yaml` içinde `image` veya `build` kullanın. `build.context` proje
köküne, `build.containerfile` bağlama göre göreli olmalıdır. Kullanıcı
şablonları `~/.config/projecthub/templates/*.yaml` altında aynı şemayı
kullanır. Şablonda `name` ve `version` isteğe bağlıdır. `services` alanındaki
yan konteynerler ana çalışma ortamıyla aynı `localhost` adresini paylaşır.
Veri hedefi tek OCI volume olarak bildirilmemişse `data_path` verin.
Proje yeniden oluşturulurken Podman `COPY` ve `ADD` girdilerini denetler.
Çalışan ortamın derleme girdilerini yenilemek için `phub apply` kullanın.
Başlatıcı ikonu için `--icon` ana sistemdeki dosyayı, `--container-icon`
konteynerdeki dosyayı seçer.

```sh
phub snapshot drone-sim --tag before-upgrade
phub export drone-sim --snapshot before-upgrade --output drone.phub.tar.zst
phub import drone.phub.tar.zst --path ./restored-drone
```

Arşivler proje dosyalarını, imajları, izole ev dizinini ve servis verilerini
içerir. Dışa aktarım tutarlı kopya için çalışan ortamı geçici olarak durdurur.
İçe aktarım aynı proje adını kullanır. Adın henüz kayıtlı olmaması ve hedef
dizinin yeni olması gerekir. Arşiv işlemleri için GNU `tar` gerekir. Arşiv
ACL’leri ve `user.*` dosya özniteliklerini korur. Açık Unix soketleri servis
başlatıldığında yeniden oluşturulur.

`clean` masaüstü kısayollarını, ikonları, pod'u ve servis verilerini siler.
`--prune-image` yerel derleme imajını da kaldırır. `delete` proje dosyalarını,
yerel derlemeyi ve kayıtlı snapshot imajlarını siler.
