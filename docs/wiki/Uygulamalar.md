# Uygulama mağazası

[English](Apps.md)

![Kurulabilen uygulamalar](images/tr/desktop-apps.webp)

Nextcloud veya Jellyfin gibi bilinen programlar, Compose dosyası yazmadan birkaç soruya yanıt vererek kurulur. Her uygulama kendi diski, kullanıcı aralığı ve sınırları olan bir [stack](Konteynerler-ve-Stackler.md#stackler) olur. Günlük, yedek, yalıtma ve yüksek erişilebilirlik onlar için de geçerlidir.

| | |
| --- | --- |
| Dosya ve fotoğraf | Nextcloud, Syncthing, Immich |
| Film, müzik, kitap | Jellyfin, Navidrome, Audiobookshelf |
| Belgeler | Paperless-ngx, Stirling PDF |
| Ev ve otomasyon | Home Assistant, n8n |
| Güvenlik | Vaultwarden, Pi-hole, AdGuard Home |
| Yazılım ve web siteleri | Gitea, WordPress |
| İzleme ve haberler | Uptime Kuma, Grafana, FreshRSS |
| Oyun | Minecraft (Java sürümü) |

## Kurulum

- **Masaüstü uygulaması**: **Uygulamalar** sayfası kurulu olanları ve kurulabilecekleri gösterir. Port, depolama ve boyut önceden doldurulur, parola ürettirilebilir. Kurulum bitince **Aç** düğmesi uygulamayı tarayıcıda açar.
- **Android uygulaması**: aynısı **Uygulamalar** sayfasındaki **Mağaza** bölümündedir.
- **Komut satırı**:

```bash
whiterctl apps list
whiterctl apps show nextcloud                                    # ayarları
whiterctl apps install nextcloud --project web --pool tank --set PORT=9000
whiterctl apps installed                                         # adresleriyle birlikte
whiterctl apps update 301
```

- **Yapay zekâ asistanları** için `list_apps`, `install_app` ve `update_stack` araçları vardır.

Kurulan uygulamalar sunucuyla birlikte açılır, örneğin elektrik kesintisinden sonra. Biri durur ve yeniden başlatılamazsa [bildirim](Bildirimler.md) gelir. Bu, **Davranış** altından değiştirilebilir.

Sunucuda stack'ler için gerekenler ve imajların indirildiği adreslere erişim olmalıdır. Parolalar kasada tutulur; uygulamaya okunabilir değişken olarak değil, dosya olarak verilir.

## Film, müzik ve fotoğraflar

Kurulumda bir [paylaşılan klasör](Paylasilan-Klasorler.md) seçerseniz uygulama, ağ sürücüsüne kopyaladığınız dosyaların aynısını kullanır. Seçmezseniz dosyaları kendi diskinde tutar.

## Pi-hole ve AdGuard Home

İkisi de 53. porttan DNS sorularını yanıtlar ve bütün evin reklamlarını engeller. Kurduktan sonra modeminizde DNS sunucusu olarak sunucunun adresini yazın. Sunucunun bir adresinde bu portu yalnızca biri kullanabilir.

## Güncelleme

**Güncelle**, aynı ana sürümün en yeni imajını indirir ve yalnızca değişenleri yeniler. Veriler kalır. İmaj indirilemezse her şey eskisi gibi çalışmayı sürdürür. Önce [yedek](Yedekleme.md) alın: birçok uygulama güncellenirken veritabanını değiştirir ve geri dönemez.

## Kendi uygulamalarınız

`--apps /etc/whiter/apps.yaml` (`WHITER_APPS`) yeni uygulamalar ekler veya aynı `id` ile hazır olanın yerine geçer. Dosya, [hazır uygulamalarla](https://github.com/serhatzahman/WhiteR-VE/tree/master/crates/whiter-oci/apps) aynı biçimde bir listedir.

## Bilinmesi gereken sınırlar

- Disk sonradan [büyütülebilir](Konteynerler-ve-Stackler.md#yönetim) ama küçültülemez.
- Uygulamanın klasörü kurulumda seçilir. Sonradan değiştirmek için Compose dosyasını düzenleyin.
- Pi-hole veya AdGuard Home'un sunucusu kapalıysa evde hiçbir ad çözülmez. Bu önemliyse modeme ikinci bir DNS sunucusu yazın.
- Vaultwarden `https` ister. [Ters proxy](Aglar.md) ile ona bir ad verin.
- Home Assistant kendi ağında olduğu için cihazları kendiliğinden bulamaz. Cihazlar adresleriyle eklenir.
- Uygulama silinince parolaları kasada kalır; oradan ayrıca silinir.
