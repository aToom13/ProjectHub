# ProjectHub durum özeti

Bu belge, çalışma ağacındaki **0.4.0** sürümünü anlatır. Uygulanan işlevler için kod ve kullanım kılavuzları esas alınır. GitHub’daki son yayımla yerel derleme ayrı ayrı sürüm kontrolü gerektirir. Depo MIT lisansı altındadır ([LICENSE](../LICENSE)). [Mimari](../ARCHITECTURE.md) · [CLI sürüm kontrolü](usage.md#setup-and-maintenance)

| Alan | Mevcut davranış |
| --- | --- |
| Proje ve imaj | Yeni bir dizin oluşturabilir veya mevcut dizini yerinde kaydedebilirsin. OCI imajı, Containerfile, işletim sistemi kataloğu ve paket seçimi desteklenir. [Yapılandırma](configuration.md) |
| CLI ve TUI | Bir projede birden fazla kabuk sekmesi açılabilir. tmux ile sekmelerden ayrılıp yeniden bağlanabilir, arka plan uygulamalarını yönetebilirsin. [Klavye kontrolleri](usage.md#dashboard-and-guest-controls) |
| Portlar ve servisler | **Runtime** ekranı yayımlanan portları, portu dinleyen süreçleri ve servis durumlarını gösterir. Yayımlanan TCP portlarını ve host ağındaki TCP dinleyicilerini Ctrl+tıklama ile HTTP üzerinden açabilirsin. [Runtime görünümü](usage.md#dashboard-and-guest-controls) |
| Görevler | Açılış, aralık, saatlik, günlük ve normal kapanış tetikleyicileri var. Komut alanı çok satır kabul eder. Kaydedilen ayarlar **Apply** ile çalışma ortamına geçer. [Görevler](configuration.md#runtime-tasks) |
| MCP | 56 araç (profiller ve `--tools` filtresiyle daraltılabilir) proje ayarlarını, güvenlik politikasını, Compose/Dev Container içe aktarımını, canlı portları, görevleri, terminal sekmelerini, uygulamaları, özel GUI’yi ve arşivleri yönetir. Bağımsız `phub-mcp` ile `phub mcp` aynı kayıt dizinini kullanır. [MCP](../MCP/README.md) |
| Grafik, editör ve aygıt | Host ekranı, özel Wayland/XWayland oturumu, uygulama başlatıcıları, VS Code Dev Containers, LSP sarmalayıcıları ve izinli aygıt aktarımı desteklenir. [Entegrasyonlar](integrations.md) |
| Kalıcı veri | `apply` çalışma ortamını yeniden oluşturur. Proje dizini, izole HOME ve yapılandırılmış servis veri dizinleri korunur. Konteyner katmanındaki veri için önce yedek veya kalıcı dizine taşıma gerekir. [Yedek ve taşıma](backup-and-transfer.md) |

## Doğrulama

Depodaki testler YAML ve registry davranışını, runtime geçişlerini, TUI’ı ve iki MCP giriş noktasını kapsar. Canlı Podman ve PTY kontrolleri ayrı bir kayıt ve geçici projelerle yürütülür. Fiziksel GPU, kamera, seri aygıt ve ses davranışı host sürücülerine, erişim izinlerine ve konuk imajına bağlıdır. [Geliştirme kontrolleri](development.md) · [Güven sınırları](../ARCHITECTURE.md#cross-cutting-rules)
