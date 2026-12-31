# Web arayüzü

[English](Web-Interface.md)

![Tarayıcıda bir kümenin genel görünümü](images/tr/web-overview.webp)

`whiterd` içinde küçük bir web arayüzü hazır gelir. Uygulamanın kurulu olmadığı bir bilgisayar veya telefon içindir. Ayrıca bir şey kurmak gerekmez, başka sunucudan da hiçbir şey yüklemez. [Masaüstü](Masaustu-Uygulamasi.md) ve [Android](Android-Uygulamasi.md) uygulamaları daha fazlasını yapar ve asıl yönetim yolu olmaya devam eder.

## Bağlanma

Siz başka türlü seçmedikçe web arayüzü **yalnızca Tailscale veya WireGuard üzerinden, bir de sunucunun kendisinden** açılır. Yerel ağdan veya internetten girildiğinde yalnızca bunu anlatan bir sayfa çıkar. Adres o zaman şöyledir: `https://<VPN'deki adres>:8443`

Evde çoğu zaman sunucunun bulunduğu ağ yeterlidir. Kurulum bunu sorar. Sonradan bir yönetici, oturum açılmış herhangi bir bilgisayarda `whiterctl web access lan` yazarak veya web arayüzünde **Ayarlar > Güvenlik** altından sayfaları o ağa açar. Adres o zaman `https://<sunucunun adresi>:8443` olur. `whiterctl web access vpn` yeniden kapatır. Değişiklik hemen ve kümedeki bütün sunucularda geçerli olur.

VPN bir kez kurulur: masaüstü uygulamasında **Ağ** sayfasından veya sunucunun üzerinden.

### Tailscale

1. Kullanacağınız bilgisayara veya telefona Tailscale kurup giriş yapın.
2. Tailscale'in [yönetim sayfasında](https://login.tailscale.com/admin/settings/keys) bir anahtar (auth key) oluşturun.
3. Masaüstü uygulamasında **Ağ > Tailscale > Kur** deyip anahtarı yapıştırın. ISO'dan kurulan sunucuda program hazırdır. Diğerlerinde önce kurun: `curl -fsSL https://tailscale.com/install.sh | sh`
4. Tarayıcıda `https://<sunucunun adı veya 100.x adresi>:8443` adresini açın.

### WireGuard

1. Masaüstü uygulamasında **Ağ > WireGuard > Yeni tünel** deyin. `wg0`, `10.99.0.1/24` ve `51820` olduğu gibi kalabilir.
2. [WireGuard uygulamasında](https://www.wireguard.com/install/) boş bir tünel oluşturun. Anahtarlarını kendisi üretir. Buradaki açık anahtarı WhiteR VE'de karşı tarafın anahtarı olarak girin, ağına `10.99.0.2/32` yazın.
3. WhiteR VE'nin gösterdiği açık anahtarla uygulamadaki tüneli tamamlayın:

```ini
[Interface]
PrivateKey = (uygulama üretir)
Address = 10.99.0.2/32

[Peer]
PublicKey = (sunucunun anahtarı)
Endpoint = 192.168.1.10:51820
AllowedIPs = 10.99.0.1/32
PersistentKeepalive = 25
```

4. Tüneli açın ve tarayıcıda `https://10.99.0.1:8443` adresine gidin.

`Endpoint` sunucunun adresidir. Evin dışından bağlanmak için buraya genel IP adresinizi veya dinamik DNS adınızı yazın, modemde UDP 51820 portunu sunucuya yönlendirin. 8443 portunu yönlendirmeyin.

Diğer cihazları sonra web arayüzünden ekleyebilirsiniz: **Ağ > WireGuard ve Tailscale > Cihaz ekle**.

### VPN olmadan

SSH tüneli sunucunun kendisi sayılır. VPN henüz kurulmadıysa da işe yarar:

```bash
ssh -L 8443:127.0.0.1:8443 root@192.168.1.10
```

Sonra `https://127.0.0.1:8443` adresini açın.

### Sertifika uyarısı

Yeni kurulan sunucu sertifikasını kendisi oluşturur, bu yüzden tarayıcı ilk girişte uyarır. Devam etmeden önce tarayıcının gösterdiği SHA-256 parmak izini sunucudakiyle karşılaştırın:

```bash
openssl x509 -in /etc/whiter/tls.crt -noout -fingerprint -sha256
```

Tarayıcının tanıdığı bir sertifika `WHITER_TLS_CERT` ve `WHITER_TLS_KEY` ile verilirse uyarı çıkmaz. `tailscale cert`, sunucunun tailnet'teki adı için böyle bir sertifika oluşturur.

## Neler yapılabilir

- **Genel bakış**: durumu söyleyen bir cümle; işlemci, bellek, depolama ve enerji grafikleri; sizi bekleyenler, bellek haritasıyla her sunucu, iş yükleri, başlatma ve durdurma, anlık görüntü, yedek, kopyalama, yalıtma, denetim kaydı, [geri dönüşüm kutusu](Sunucu-Bakimi.md#geri-dönüşüm-kutusu); yeni makine, konteyner ve stack. Her iş yükünün [başlatma sırası](Sunucu-Bakimi.md#başlatma-sırası), [işlemci sınırları](Sunucu-Bakimi.md) ve sunucudan aldığı [kartlar ve USB aygıtları](Sunucu-Bakimi.md#sanal-makineye-kart-ve-usb-aygıtı) da buradadır. İş yükleri [etikete](Konteynerler-ve-Stackler.md#etiketler-ve-notlar) göre süzülür; **Seç** ile birkaçı birden başlatılır, durdurulur, yedeklenir veya etiketlenir.
- **Konsol**: konteyner ve stack'lerin kabuğu, sanal makinelerin seri konsolu ve ekranı, [ses ve ortak panoyla](Masaustu-Uygulamasi.md#ses-ve-pano).
- **Topoloji**: soldan sağa bir çizim: dışarısı, güvenlik duvarı, ağlar ve içindeki iş yükleriyle her sunucu; ağlardan geçen trafik ve iş yüklerinin yükü; altında aynısı liste olarak; iş yükünü başka sunucuya taşıma.
- **Uygulamalar**: [uygulama mağazasından](Uygulamalar.md) kurma ve güncelleme.
- **Depolama**: havuzlar, doluluk geçmişi ve [tahmini](Depolama-ve-Aktarma.md#ne-zaman-dolacak), [havuzun diskleri](Sunucu-Bakimi.md#havuzun-diskleri) (aynalama, disk değiştirme, aylık denetim), [NAS ya da başka bir sunucunun depolaması](Depolama-ve-Aktarma.md#nas-ya-da-başka-bir-sunucunun-depolaması), imaj ve ISO yükleme, katalog, [paylaşılan klasörler](Paylasilan-Klasorler.md).
- **Yedekleme**: depolar, planlar, denetleme, deneme ve geri yükleme, [her şeyin ne kadar korunduğu](Yedekleme.md#her-şey-ne-kadar-korunuyor), [başka yerdeki kopyalar](Kume.md#başka-yerdeki-kopyalar), [felaket planları](Kume.md#felaket-planları) ve [bilgisayarlarınızın yedeği](Bilgisayar-Yedekleri.md).
- **Ağ**: köprüler, WireGuard, Tailscale, yayınlanan servisler, erişim anahtarları ve [sunucunun ağ kartları](Sunucu-Bakimi.md).
- **Güvenlik duvarı**: iş yükünün kendi sekmesinde.
- **Ayarlar**: görünüm, dil, parola, ikinci adım, [geçiş anahtarları](Kullanicilar.md#geçiş-anahtarları), projeler, [kullanıcılar ve giriş](Kullanicilar.md), bildirimler, [e-posta](Bildirimler.md#e-postayla), uyarı kuralları, kasa, [UPS](Elektrik-Kesintisi.md), [işletim sistemi güncellemeleri](Sunucu-Bakimi.md#i̇şletim-sistemi-güncellemeleri), tek sunucunun veya [bütün sunucuların](Kume.md#bütün-sunucuları-güncelleme) [güncellenmesi](Kurulum.md#güncelleme), destek paketiyle birlikte [sağlık denetimi](Sunucu-Bakimi.md#sağlık-denetimi) ve [kayıt sunucusu](Bildirimler.md).

![Tarayıcıda topoloji](images/tr/web-topology.webp)

<table><tr>
<td width="40%" align="center"><img src="images/tr/web-create.webp" alt="İş yükü oluşturma"><br><sub>İş yükü oluşturma</sub></td>
<td width="40%" align="center"><img src="images/tr/web-console.webp" alt="Bir sanal makinenin seri konsolu"><br><sub>Bir sanal makinenin seri konsolu</sub></td>
<td width="20%" align="center"><img src="images/tr/web-phone.webp" alt="Telefonda"><br><sub>Telefonda</sub></td>
</tr></table>

## Güvenlik

- `/etc/whiter/whiterd.env` içindeki `WHITER_WEB_ACCESS`, sunucunun neyle başlayacağını söyler: `vpn` varsayılandır, `lan` sayfayı yerel ağa da açar. Bir yöneticinin `whiterctl web access` ile veya **Ayarlar > Güvenlik** altından seçtiği, bu ikisinden önce gelir. `off` sayfayı tümüyle kapatır ve bunu yalnızca bu dosya değiştirir. Dosyayı değiştirdikten sonra servisi yeniden başlatın: `systemctl restart whiterd`
- `lan`, 8443 portuna ulaşabilen herkese açar. İnternetten erişilen bir sunucuda kullanmayın.
- Bu ayar yalnızca sayfa içindir. Uygulamaların kullandığı API eskisi gibi erişilebilir kalır ve her zaman giriş ister.
- Tehlikeli işlemler uygulamalardaki onayın aynısını ister, her şey denetim kaydına yazılır.
- Oturum yalnızca açık olan sekmede saklanır. Bir saat sonra veya 15 dakika kullanılmayınca biter.
- Tarayıcı yalnızca `whiterd` içinden gelen kodu çalıştırır.

## Bilinmesi gereken sınırlar

- Donanım değişikliklerinin çoğu ve Windows uzak masaüstü (RDP) yalnızca masaüstü uygulamasındadır.
- [Başka yerdeki kopyalar](Kume.md#başka-yerdeki-kopyalar) API üzerinden kurulur. Sayfa, onları kullanan planları gösterir.
- Tarayıcılar, sayfanın panoyu okumasından önce sorar. Firefox ve Safari buna sürekli izin vermez; orada metin için küçük bir pencere açılır.
- [Geçiş anahtarları](Kullanicilar.md#geçiş-anahtarları) ve güvenlik anahtarları (FIDO2) yalnızca arayüz, tarayıcının güvendiği bir sertifikası olan bir adla açıldığında çalışır; IP adresiyle açıldığında çalışmaz. Parola ve ikinci adım her yerde çalışır.
- Tailscale ve WireGuard, o anda bağlı olduğunuz sunucuda kurulur.
- Bağlı olduğunuz tüneli kaldırırsanız bağlantınız kesilir.
- Aynı sunucuda `whiterd` önünde çalışan bir ters proxy, sunucunun kendisi sayılır ve sayfayı kendisine ulaşabilen herkese açar.
