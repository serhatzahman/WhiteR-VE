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
| Güvenlik | Vaultwarden |
| Yazılım ve web siteleri | Gitea, WordPress |
| İzleme ve haberler | Uptime Kuma, Grafana, FreshRSS |
| Oyun | Minecraft (Java sürümü) |

## Kurulum

- **Masaüstü uygulaması**: **Uygulamalar** sayfası kurulu olanları ve kurulabilecekleri gösterir. Port, depolama ve boyut önceden doldurulur, parola ürettirilebilir. Kurulum bitince **Aç** düğmesi uygulamayı tarayıcıda açar.
- **Android uygulaması**: aynısı **Mağaza** sekmesindedir.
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

## Güncelleme

**Güncelle**, aynı ana sürümün en yeni imajını indirir ve yalnızca değişenleri yeniler. Veriler kalır. İmaj indirilemezse her şey eskisi gibi çalışmayı sürdürür. Önce [yedek](Yedekleme.md) alın: birçok uygulama güncellenirken veritabanını değiştirir ve geri dönemez.

## Kendi uygulamalarınız

`--apps /etc/whiter/apps.yaml` (`WHITER_APPS`) yeni uygulamalar ekler veya aynı `id` ile hazır olanın yerine geçer. Dosya, [hazır uygulamalarla](https://github.com/serhatzahman/WhiteR-VE/tree/master/crates/whiter-oci/apps) aynı biçimde bir listedir.

## Bilinmesi gereken sınırlar

- Diskin boyutu sonradan değiştirilemez. Film ve fotoğraf çok yer kaplar.
- 1024'ün altındaki portlar kullanılamaz. 53. porttan yanıt vermesi gereken Pi-hole ve AdGuard Home bu yüzden yoktur.
- Film ve müzikler Jellyfin ile Navidrome'un yanındaki dosya sayfasından yüklenir. Sunucunun klasörleri bağlanamaz.
- Vaultwarden `https` ister. [Ters proxy](Aglar.md) ile ona bir ad verin.
- Home Assistant kendi ağında olduğu için cihazları kendiliğinden bulamaz. Cihazlar adresleriyle eklenir.
- Uygulama silinince parolaları kasada kalır; oradan ayrıca silinir.
