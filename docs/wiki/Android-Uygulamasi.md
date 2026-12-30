# Android uygulaması

[English](Android-App.md)

<table><tr>
<td width="25%" align="center"><img src="images/tr/phone-overview.webp" alt="Genel Bakış"><br><sub>Genel Bakış</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-topology.webp" alt="Topoloji"><br><sub>Topoloji</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-network.webp" alt="Ağ"><br><sub>Ağ</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-settings.webp" alt="Ayarlar"><br><sub>Ayarlar</sub></td>
</tr></table>

Uygulama Android 8 ve üstünde, 64 bit telefon ve tabletlerde çalışır. İçinde tarayıcı yoktur. Sunucuyla konuşan kısım masaüstü uygulamasındaki Rust kodunun aynısıdır.

- **Genel bakış**: kaç iş yükünün çalıştığını ve sizi kaç şeyin beklediğini söyleyen bir cümle, işlemci ve bellek için iki küçük grafik, ardından bekleyenlerin listesi (onaylar, ulaşılamayan sunucular, hata veren iş yükleri, dolmak üzere olan depolama, uygulama güncellemeleri) ve bellek haritası ile iş yükleriyle birlikte her sunucu. İş yükünün yanındaki menüden başlatılır, durdurulur ve yedeklenir. **Yalıt**, konuk sistemin bütün ağ bağlantısını anında keser; yanlışlıkla olmasın diye kaydırarak onaylanır.
- Bir [etikete](Konteynerler-ve-Stackler.md#etiketler-ve-notlar) dokununca yalnızca onu taşıyanlar kalır; yanındaki menü hepsini birden başlatır, durdurur veya yedekler.
- Her iş yükünün kendi sayfası vardır: etiketler ve notlar, grafikler, [anlık görüntüler](Anlik-Goruntu-ve-Grafikler.md), yedekler ve denetim kaydı. Yeni makine ve konteyner üstteki **+** ile oluşturulur.
- **Uygulamalar**: [uygulama mağazası](Uygulamalar.md) ve kurulu olanların sayfaları.
- **Yedekleme**: depolar, geri yükleme noktaları ve anında kurtarma; yedeklerin her iş yükünü ne kadar koruduğu (3-2-1 puanı) ve silinen iş yükünün geri getirildiği veya tümüyle silindiği geri dönüşüm kutusu.
- **Topoloji**: her ağ için bir panel; altında sunucular ve bir çizgiye bağlı iş yükleri. Yolunu görmek için bir iş yüküne, ağa veya sunucuya dokunun.
- **Menü > Ağ**: ağlar ve dağıttıkları adresler, WireGuard, Tailscale ve Headscale, yayımlanan servisler.
- **Menü > Sunucular**: bakım, diskler, enerji, [UPS](Elektrik-Kesintisi.md) ve [güncelleme](Kurulum.md#güncelleme); puanıyla ve yolunda olmayanlarla birlikte [sağlık kontrolü](Sunucu-Bakimi.md); her havuzun diskleri ve havuzu baştan sona okuyan denetim (şimdi veya her ay). **Menü > Paylaşılan klasörler**: [ağ sürücüleri](Paylasilan-Klasorler.md). **Menü > Kullanıcılar**: [kimlerin girebildiği](Kullanicilar.md). **Menü > MCP ve anahtarlar**: yapay zekâ asistanlarının erişimi ve onayları.
- **Menü > Ayarlar**: hesap, kümeler, [bildirimler](Bildirimler.md#telefonda), uyarı kuralları, sunucu ayarlarının şifreli yedeği, tema, vurgu rengi, Türkçe ve İngilizce.
- Ana ekran widget'ı iş yüklerini, yükü ve bekleyen onayları gösterir.
- Giriş bilgileri ve tüneller telefonun anahtar deposuyla şifrelenir. **Parmak izi veya yüzle kilitle** açıkken bu denetim yapılmadan giriş okunamaz. Zarar verebilecek işlemler parmak izi, yüz veya ekran kilidini yeniden sorar.

<table><tr>
<td width="25%" align="center"><img src="images/tr/phone-approval.webp" alt="Onay bekleyen istek"><br><sub>Onay bekleyen istek</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-workload.webp" alt="Bir sanal makine"><br><sub>Bir sanal makine</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-create.webp" alt="Yeni iş yükü"><br><sub>Yeni iş yükü</sub></td>
<td width="25%" align="center"><img src="images/tr/phone-apps.webp" alt="Uygulama mağazası"><br><sub>Uygulama mağazası</sub></td>
</tr></table>

## Kurulum

[Sürümler](https://github.com/serhatzahman/WhiteR-VE/releases) sayfasındaki `.apk` dosyasını telefonda indirip açın. Android bir kez, tarayıcının uygulama kurmasına izin verip vermediğinizi sorar. Yeni sürümler aynı şekilde üzerine kurulur, ayarlar kalır.

## Konsollar

<img src="images/phone-console.webp" alt="Bir konteynerin kabuğu" width="270">

Ekran, kabuk, seri konsol ve uzak masaüstü vardır. Ek tuş satırında `Ctrl`, `Alt`, `Esc`, `Tab` ve oklar bulunur. Konuk sistemin klavye düzeni ayarlardan seçilir (ABD veya Türkçe Q). Ekranın sesi, hoparlör simgesine dokunana kadar kapalıdır. Konukta bir metin kopyalanınca onu telefonun panosuna alan bir düğme çıkar ([konukta gerekenler](Masaustu-Uygulamasi.md#ses-ve-pano)).

## Ayrı uygulama gerektirmeyen WireGuard

WireGuard uygulamanın içindedir. VPN izni istemez, tüneli yalnızca bu uygulama kullanır.

- **Ağ > WireGuard > Bu telefonu bağla** telefonu kümenin bir tüneline ekler. Anahtar telefonda üretilir ve orada kalır. Tünelin UDP portu internetten sunucuya yönlenmelidir.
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
- Telefondan silinen iş yükü, soruda kapatılmadıkça yedi gün geri dönüşüm kutusunda bekler. Başka bir gün sayısı masaüstünden, web arayüzünden veya `whiterctl` ile seçilir.
- Havuza ikinci disk, bozulan diskin yerine yenisi, destek paketi, başlama sırası, işlemci sınırları, kayıt sunucusu, felaket planları, bilgisayar yedekleri ve bütün sunucuların güncellenmesi masaüstünde, web arayüzünde veya `whiterctl` içindedir.
- Yedek depoları ve planlar masaüstünden ayarlanır. Kasa, iş yükünün güvenlik duvarı, donanım değişiklikleri ve başka hesapla girişin sağlayıcısı da öyle.
- Uzak masaüstü telefondan doğrudan bağlanır; telefon konuğa kendisi veya tünelden ulaşabilmelidir.
- Widget yaklaşık on beş dakikada bir yenilenir, güç tasarrufunda daha geç.
