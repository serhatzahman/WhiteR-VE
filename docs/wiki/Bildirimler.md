# Bildirimler

[English](Notifications.md)

WhiteR VE bir sorun olunca haber verir: telefonda, masaüstü uygulamasında, komut satırında, e-postayla ve Telegram gibi hizmetlerle.

| Neyi haber verir | |
| --- | --- |
| Sunucular | Sunucu artık yanıt vermiyor veya yeniden yanıt veriyor |
| Disk ve depolama | Disk bozulduğunu bildiriyor, depolama havuzuna ulaşılamıyor veya havuz [14 gün içinde dolacak](Depolama-ve-Aktarma.md#ne-zaman-dolacak) |
| Elektrik | [Elektrik kesildi](Elektrik-Kesintisi.md), geri geldi veya sunucu kapanıyor |
| Uyarı kuralları | İşlemci, sıcaklık veya dolu alan yeterince uzun süre sınırınızın üstünde kaldı; normale dönünce de haber verir |
| İş yükleri | Çalışması gereken bir şey durdu ve yeniden başlatılamadı |
| Uygulamalar | [Yeni sürüm var](Uygulamalar.md#güncelleme) veya bir güncelleme çalışmadığı için geri alındı |
| Yedekler | Planlı yedek, ikinci depoya kopyası veya testi başarısız oldu |
| Onaylar | Biri sizi bekliyor |
| Küme | Birinin ilgilenmesi gereken diğer her şey |

Herkes yalnızca kendi projelerini duyar, kimse kendi isteğini duymaz. Son 200 bildirim saklanır. Süren bir sorun bir kez bildirilir.

## Telefonda

<img src="images/tr/phone-notifications.webp" alt="Android uygulamasının bildirimleri" width="270">

[Android uygulamasında](Android-Uygulamasi.md) **Ayarlar > Bildirimler** altından seçilir:

- **15 dakikada bir**: telefon arada bir sorar. Pil neredeyse hiç harcanmaz.
- **Anında**: telefon bağlı kalır ve saniyeler içinde haber verir. Dinlediği sürece Android sessiz bir bildirim gösterir. Android uyuyan telefonda bağlantıyı kesmesin diye uygulama pili kısıtlamasız kullanma izni ister.

Telefon yalnızca kendi sunucunuzla konuşur; sertifika denetimi ve varsa WireGuard tüneli burada da geçerlidir. Google'ın veya başkasının hizmeti kullanılmaz. Telefonun yalnızca bildirimleri okuyabilen ayrı bir erişim anahtarı vardır. Bu yüzden kaybolan telefon hiçbir şeyi açmaz ve giriş süresi dolunca da bildirim gelir. Anahtar, erişim anahtarları listesinde görünür ve oradan silinebilir. Parola değişince o da biter, telefonda yeniden giriş yapınca yenilenir.

Kilitli telefon yalnızca ilgilenmeniz gereken bir şey olduğunu gösterir.

## Masaüstünde ve komut satırında

Masaüstü uygulamasında bildirimler zil simgesindedir.

```bash
whiterctl notices             # son bildirimler
whiterctl notices --follow    # yenileri de geldikçe
```

Programlar `GET /api/v1/notices?after=<son numara>&wait=300` adresini sorar; yeni bir şey olur olmaz yanıt gelir. Bunun anahtarı `whiterctl tokens create izleme --scope notices` ile alınır.

## E-postayla

Sunucu bildirimleri sizin bir e-posta hesabınızla gönderir. Masaüstü uygulamasında **Ayarlar > Uyarılar ve enerji** altında, web arayüzünde ve telefonda ayarlardadır. Komut satırıyla:

```bash
whiterctl mail set --host smtp.gmail.com --username ben@gmail.com --from ben@gmail.com --to ben@gmail.com
whiterctl mail test
```

Google ve Microsoft normal parola yerine uygulama parolası ister. Parola kasada saklanır. **Yalnızca acil olanlar** (`--critical-only`) iyi haberleri ve küçük şeyleri göndermez. Kümede her bildirimi tek bir sunucu gönderir.

## Telegram, Discord, Slack, ntfy, Gotify

`/etc/whiter/webhooks.json` gibi, yalnızca root'un okuyabildiği (`chmod 600`) bir dosya hazırlayın:

```json
[
  { "name": "telefon", "kind": "telegram", "url": "https://api.telegram.org/bot<TOKEN>/sendMessage", "telegram_chat_id": "123456" },
  { "name": "ntfy", "kind": "ntfy", "url": "https://ntfy.sh", "ntfy_topic": "kimsenin-bilemeyecegi-bir-ad" },
  { "name": "ekip", "kind": "discord", "url": "https://discord.com/api/webhooks/..." }
]
```

Dosyayı kümenin her sunucusunda `--webhooks /etc/whiter/webhooks.json` ile veya `/etc/whiter/whiterd.env` içinde `WHITER_WEBHOOKS` ile belirtip `whiterd`'yi yeniden başlatın. Bildirimlerdeki adlar ve nedenler o hizmete İngilizce olarak gider. Yalnızca internetteki `https` adreslerine izin verilir.

## Kayıt sunucusuna (syslog)

Şirketler çoğu zaman bütün sistemlerinin kayıtlarını tek yerde toplar. Uyarıların yanındaki **Kayıt sunucusu (syslog)** bölümü veya `whiterctl syslog set logs.example.org --protocol tcp`, kimin ne yaptığını (denetim kaydı) ve bildirimleri böyle bir sunucuya RFC 5424 biçiminde gönderir. Kümenin tek ayarı vardır; her sunucu kendi gördüğünü gönderir. `whiterctl syslog test` ulaşıp ulaşmadığını görmek için bir satır gönderir.

## Uyarı kuralları

Kurallar masaüstünde **Ayarlar > Uyarılar ve enerji** altından veya telefonun ayarlarından eklenir. Değer seçilen süre boyunca sınırın üstünde kalınca bir kez, aynı süre altında kalınca bir kez haber verilir.

## Bilinmesi gereken sınırlar

- Bütün sunucular kapalıysa veya internetsizse kimse haber veremez. Bunun için sunucuyu dışarıdan izleyen bir şey kullanın.
- Derin uykudaki telefon kopan bağlantıyı birkaç dakika sonra fark edebilir. Yine de her çeyrek saatte bir sorar.
- Bazı üreticiler izin verilse de arka plandaki uygulamaları durdurur. O zaman **15 dakikada bir** seçeneği veya ntfy gibi bir hizmet daha güvenilirdir.
