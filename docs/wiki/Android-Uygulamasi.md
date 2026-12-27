# Android uygulaması

[English](Android-App.md)

<table><tr>
<td width="25%" align="center"><img src="images/tr/phone-overview.webp" alt="Genel Bakış"><br><sub>Genel Bakış</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-workloads.webp" alt="VM / CT"><br><sub>VM / CT</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-network.webp" alt="Ağ ve DR"><br><sub>Ağ ve DR</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-settings.webp" alt="Ayarlar"><br><sub>Ayarlar</sub></td>
</tr></table>

Uygulama Android 8 ve üstünde, 64 bit telefon ve tabletlerde çalışır. İçinde tarayıcı yoktur. Sunucuyla konuşan kısım masaüstü uygulamasındaki Rust kodunun aynısıdır.

- **Genel Bakış**: kümenin yükü, dikkat isteyenler, bekleyen onaylar, konsollar ve **Acil yalıtım**. Kaydırınca konuk sistemin bütün ağ bağlantısı anında kesilir.
- **VM / CT**: başlatma, durdurma, grafikler, [anlık görüntüler](Anlik-Goruntu-ve-Grafikler.md), yedekler, denetim kaydı ve konsollar. Yeni makine ve konteyner üstteki düğmeyle oluşturulur.
- **Mağaza**: [uygulama mağazası](Uygulamalar.md) ve kurulu olanların sayfaları.
- **Ağ ve DR**: Tailscale ve Headscale, WireGuard, ağlar ve dağıttıkları adresler, yedekler, kurtarma açılışı, yapay zekâ asistanlarının onayları, depolama, enerji ve grafikleriyle sunucular.
- **Ayarlar**: hesap, kümeler, [bildirimler](Bildirimler.md#telefonda), uyarı kuralları, sunucu ayarlarının şifreli yedeği, tema, vurgu rengi, Türkçe ve İngilizce.
- Ana ekran widget'ı iş yüklerini, yükü ve bekleyen onayları gösterir.
- Giriş bilgileri ve tüneller telefonun anahtar deposuyla şifrelenir. **Parmak izi veya yüzle kilitle** açıkken bu denetim yapılmadan giriş okunamaz. Zarar verebilecek işlemler parmak izi, yüz veya ekran kilidini yeniden sorar.

<table><tr>
<td width="25%" align="center"><img src="images/tr/phone-approval.webp" alt="Onay bekleyen istek"><br><sub>Onay bekleyen istek</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-workload.webp" alt="Bir sanal makine"><br><sub>Bir sanal makine</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-create.webp" alt="Yeni iş yükü"><br><sub>Yeni iş yükü</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-apps.webp" alt="Uygulama mağazası"><br><sub>Uygulama mağazası</sub></td>
</tr></table>

## Konsollar

<img src="images/phone-console.webp" alt="Bir konteynerin kabuğu" width="270">

Ekran, kabuk, seri konsol ve uzak masaüstü vardır. Ek tuş satırında `Ctrl`, `Alt`, `Esc`, `Tab` ve oklar bulunur. Konuk sistemin klavye düzeni ayarlardan seçilir (ABD veya Türkçe Q).

## Ayrı uygulama gerektirmeyen WireGuard

WireGuard uygulamanın içindedir. VPN izni istemez, tüneli yalnızca bu uygulama kullanır.

- **Ağ ve DR > WireGuard > Bu telefonu bağla** telefonu kümenin bir tüneline ekler. Anahtar telefonda üretilir ve orada kalır. Tünelin UDP portu internetten sunucuya yönlenmelidir.
- Giriş ekranındaki **WireGuard ile bağlan**, `wg-quick` için hazırlanmış `.conf` dosyasını okur.
- Tünelin içinde API aynı portu dinlemelidir.

Telefonda Tailscale uygulaması çalışıyorsa tailnet adları da küme adresi olarak kullanılabilir.

## Derleme ve paketler

JDK 17, NDK'lı Android SDK ve `rustup target add aarch64-linux-android x86_64-linux-android` gerekir.

```bash
cd apps/android && ./gradlew testDebugUnitTest assembleDebug     # denemek için
scripts/package-android.sh                                       # target/packages: .apk ve .aab
```

Windows'ta aynı işi `scripts\package-android.ps1` yapar. Paketler imzalanmadan kurulamaz. Anahtarın nasıl oluşturulacağı betiklerin içinde yazar. Anahtarı saklayın: güncellemeler aynı anahtarla imzalanmalıdır.

## Bilinmesi gereken sınırlar

- Kendi Compose dosyanızla kurulan stack'ler masaüstünden veya `whiterctl` ile oluşturulur. Telefon var olanları yönetir.
- Yedek depoları ve planlar masaüstünden ayarlanır.
- Uzak masaüstü telefondan doğrudan bağlanır; telefon konuğa kendisi veya tünelden ulaşabilmelidir.
- Widget yaklaşık on beş dakikada bir yenilenir, güç tasarrufunda daha geç.
