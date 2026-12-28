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
whiterctl apps updates                                           # hangilerinin yeni sürümü var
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

Küme günde bir kez, çalışan stack'lerin imajlarının yenisi çıkmış mı diye bakar. Çıkmışsa uygulamanın yanında **Yeni sürüm var** yazar ve [bildirim](Bildirimler.md) gelir. **Güncellemeleri denetle** hemen bakar.

**Güncelle** şunları yapar:

1. Stack'in diskinin [anlık görüntüsü](Anlik-Goruntu-ve-Grafikler.md) alınır. Klasör havuzlarında stack bunun için kısa süre durup yeniden açılır.
2. Aynı ana sürümün en yeni imajları indirilir, yalnızca değişen servisler yenilenir. Veriler kalır.
3. Servisler üç dakika içinde ayağa kalkmazsa her şey kendiliğinden eski hâline döner ve nedeni bildirilir. Çalışırsa anlık görüntü silinir.

Anlık görüntü olmadan güncellemek için **Çalışmazsa kendiliğinden geri dön** seçeneğini kapatın veya `whiterctl apps update 301 --no-snapshot` yazın. Uygulama açılıyor ama yanlış çalışıyorsa bunu yalnızca siz görebilirsiniz. Önemli veriler için önce [yedek](Yedekleme.md) alın: birçok uygulama güncellenirken veritabanını değiştirir ve sonradan geri dönemez.

## Kendi uygulamalarınız

`--apps /etc/whiter/apps.yaml` (`WHITER_APPS`) yeni uygulamalar ekler veya aynı `id` ile hazır olanın yerine geçer. Dosya, [hazır uygulamalarla](https://github.com/serhatzahman/WhiteR-VE/tree/master/crates/whiter-oci/apps) aynı biçimde bir listedir.

## Bilinmesi gereken sınırlar

- Yalnızca aynı etiketin altındaki yeni imaj bulunur. Örneğin `nextcloud:33` için 33'ün düzeltmeleri görünür, 34 görünmez. Özetiyle (`@sha256:…`) sabitlenmiş imajlar denetlenmez.
- Güncelleme geri alınırsa o birkaç dakikada yazılanlar kaybolur.
- Klasör havuzlarında anlık görüntü, stack çalışırken silinemez. O zaman `before-update` adıyla kalır; stack'i durdurunca silebilirsiniz.
- Disk sonradan [büyütülebilir](Konteynerler-ve-Stackler.md#yönetim) ama küçültülemez.
- Uygulamanın klasörü kurulumda seçilir. Sonradan değiştirmek için Compose dosyasını düzenleyin.
- Pi-hole veya AdGuard Home'un sunucusu kapalıysa evde hiçbir ad çözülmez. Bu önemliyse modeme ikinci bir DNS sunucusu yazın.
- Vaultwarden `https` ister. [Ters proxy](Aglar.md) ile ona bir ad verin.
- Home Assistant kendi ağında olduğu için cihazları kendiliğinden bulamaz. Cihazlar adresleriyle eklenir.
- Uygulama silinince parolaları kasada kalır; oradan ayrıca silinir.
