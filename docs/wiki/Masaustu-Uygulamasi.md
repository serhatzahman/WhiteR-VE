# Masaüstü uygulaması

[English](Desktop-App.md)

![Bir kümenin genel görünümü](images/tr/desktop-overview.webp)

`whiter-desktop`, kümeyi Windows ve Linux'tan yönetir. Her şeyi kendisi çizer; içinde tarayıcı yoktur.

```bash
cargo run --release -p whiter-desktop
```

- **Genel bakış**: kaç iş yükünün çalıştığını ve sizi kaç şeyin beklediğini söyleyen bir cümle; işlemci, bellek, depolama ve enerji için birer grafik; bekleyenlerin listesi ve her biri için gidilecek yer; iş yükleri ve her sunucunun bellek haritası. İş yükleri aranır, türe ve [etikete](Konteynerler-ve-Stackler.md#etiketler-ve-notlar) göre süzülür. Bir iş yükünün sayfası canlı veya son saat, gün, hafta, ay, yıl için ölçümleri gösterir.
- **Seç** ile birkaç iş yükü birden başlatılır, durdurulur, yedeklenir veya etiketlenir. İşler sırayla yapılır, bitene kadar uygulama açık kalmalıdır.
- Her iş yükünün kendi sayfası vardır: aygıtlar, [grafikler, anlık görüntüler](Anlik-Goruntu-ve-Grafikler.md), yedekler ve denetim kaydı. `Ctrl+K` ile her yerden açılır.
- **Topoloji**: her ağ için bir satır, her sunucu için bir sütun; tüneller ve ağ kartları soldadır. İş yükü, ağının çizgisiyle sunucusunun kesiştiği yerde durur. Bir şey seçilince yalnızca onun yolu görünür. Çalışan makine başka sunucuya sürüklenince oraya taşınır.
- **Yeni iş yükü**: hazır imajdan, ISO'dan veya boş diskten sanal makine; sistem konteyneri; Compose stack'i.
- **Uygulamalar**: [uygulama mağazası](Uygulamalar.md).
- **Yedekleme**, **Ağ**, **Ayarlar**: yedek depoları, planlar, ağlar, WireGuard, Tailscale, ters proxy, erişim anahtarları, kullanıcılar, kotalar, uyarılar, takvim, imajlar ve önyükleme ortamları.
- **Sunucu bakımı** ([ayrıntı](Sunucu-Bakimi.md)): **Ayarlar > Sunucular** altında puanıyla birlikte sağlık kontrolü ve destek paketi, her havuzun diskleri (şimdi denetle, aylık denetim, ayna diski ekle, disk değiştir, disk çıkar) bütün sunucuların sırayla güncellenmesi, bekleyen işletim sistemi güncellemelerinin sayısı ve sunucunun bir NAS ya da dosya sunucusundan bağladığı klasörler vardır. **Ayarlar > Projeler ve erişim** altında kayıt sunucusu ve web arayüzünün nereden açılacağını belirleyen seçim bulunur. **Yedekleme** sayfası koruma puanını, geri dönüşüm kutusunu, [bilgisayar yedeklerini](Bilgisayar-Yedekleri.md) ve felaket planlarını gösterir; planlar buradan denenir, uygulanır ve temizlenir.
- Silinen iş yükü, pencerede yazan gün kadar geri dönüşüm kutusunda kalır; `0` yazılırsa hemen silinir. İş yükünün pencerelerinden başlama sırası, ardından beklenecek süre ve işlemci sınırı, ağırlığı, çekirdekleri de ayarlanır.
- `Ctrl+K` her iş yükünü ve her komutu bulur.
- Onay gereken işler arka planda bekler. Başkalarının istekleri ve [bildirimler](Bildirimler.md) zil simgesindedir.
- Giriş, istenirse işletim sisteminin kimlik deposunda saklanır.

<table><tr>
<td width="50%" align="center"><img src="images/tr/desktop-create-vm.webp" alt="Sanal makine oluşturma"><br><sub>Sanal makine oluşturma</sub></td>
<td width="50%" align="center"><img src="images/tr/desktop-palette.webp" alt="Ctrl+K her şeyi bulur"><br><sub>Ctrl+K her şeyi bulur</sub></td>
</tr><tr>
<td width="50%" align="center"><img src="images/tr/desktop-settings.webp" alt="Tema, vurgu rengi ve dil"><br><sub>Tema, vurgu rengi ve dil</sub></td>
<td width="50%" align="center"><img src="images/tr/desktop-access.webp" alt="Projeler, hesap ve kullanıcılar"><br><sub>Projeler, hesap ve kullanıcılar</sub></td>
</tr></table>

## Kurulum

[Sürümler](https://github.com/serhatzahman/WhiteR-VE/releases) sayfasında hazır paketler vardır: Windows 10 ve 11 için `.msi`, Debian ve Ubuntu için `.deb`, kurulum gerektirmeyen `.AppImage`. Paketler tanınmış bir kurum tarafından imzalanmadığı için Windows uyarır: **Ek bilgi > Yine de çalıştır**.

## Konsollar

![Çalışan iş yüklerinin konsolları](images/tr/desktop-consoles.webp)

Her konsol ayrı penceredir; birden çok ekrana dağıtılabilir.

- **Ekran**, sanal makinenin çizdiğini ilk açılıştan itibaren gösterir. Konukta ağ veya program gerekmez.
- **Seri konsol / Kabuk**, sanal makinenin seri konsolu veya konteynerin kabuğudur. Sanal makinede bir şey görünmesi için sistem ilk seri portu kullanmalıdır (Linux'ta `console=ttyS0`).
- **Uzak masaüstü**, bilgisayarın ulaşabildiği bir RDP sunucusuna doğrudan bağlanır.

### Ses ve pano

İkisi de pencerenin üstündeki düğmelerle açılıp kapanır.

- **Ses**: sanal makinenin ve uzak masaüstünün sesi bu bilgisayardan gelir.
- **Pano**: burada kopyalanan metin orada yapıştırılabilir, tersi de olur. Sanal makinede küçük bir program gerekir: Linux'ta `spice-vdagent` (masaüstülü dağıtımların çoğunda hazırdır), Windows'ta [SPICE guest tools](https://www.spice-space.org/download.html). Uzak masaüstünde bir şey gerekmez.
- Güncellemeden önce açık olan makineler kapatılıp yeniden başlatılınca ikisine de kavuşur. İçeriden yeniden başlatmak yetmez.

## Paketleri derleme

```bash
scripts/package-desktop-linux.sh       # target/packages: .deb ve .AppImage
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-desktop-windows.ps1   # target\packages: .msi
```

Dağıtacaksanız `.msi` dosyasını kendi sertifikanızla imzalayın.

## Bilinmesi gereken sınırlar

- Bilgisayarın USB aygıtları sanal makineye aktarılamaz, mikrofon desteği yoktur.
- Pano yalnızca metin taşır, en çok yaklaşık 1 MB.
- Ses ve panosu olan makine, 0.6.0'dan eski sürümlü bir sunucuya çalışırken taşınamaz.
- Uzak masaüstünde sürücü paylaşımı yoktur.
- **Yeniden başlat** makineyi kapatıp açar. O ana kadar uygulama açık kalmalıdır.
- Tek makinenin güvenlik duvarı kuralları `whiterctl` veya açıklama dosyasıyla değiştirilir.
- Linux'ta girişin saklanması için GNOME Keyring veya KWallet gibi bir servis gerekir.
- Felaket planı oluşturma, dizin (LDAP) ayarı, sunucunun ağ kartları ve bilgisayar yedeklerinin ayarları [web arayüzünden](Web-Arayuzu.md) veya `whiterctl` ile yapılır. Uygulama planları gösterir ve çalıştırır, yenisini oluşturmaz.
