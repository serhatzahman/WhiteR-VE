# Masaüstü uygulaması

[English](Desktop-App.md)

![Bir kümenin genel görünümü](images/tr/desktop-overview.webp)

`whiter-desktop`, kümeyi Windows ve Linux'tan yönetir. Her şeyi kendisi çizer; içinde tarayıcı yoktur.

```bash
cargo run --release -p whiter-desktop
```

- **Genel bakış**: kümenin yükü, belleği hangi iş yüklerinin kullandığıyla sunucular, aranabilen ve süzülebilen iş yükleri; canlı veya son saat, gün, hafta, ay, yıl için ölçümler.
- Her iş yükünün kendi sayfası vardır: aygıtlar, [grafikler, anlık görüntüler](Anlik-Goruntu-ve-Grafikler.md), yedekler ve denetim kaydı. Yandaki listeden her yerden açılır.
- **Topoloji**: tünellerden ve ağ kartlarından ağlara, oradan sunuculardaki iş yüklerine giden harita. Bir şey seçilince yalnızca onun yolu görünür. Çalışan makine başka sunucuya sürüklenince oraya taşınır.
- **Yeni iş yükü**: hazır imajdan, ISO'dan veya boş diskten sanal makine; sistem konteyneri; Compose stack'i.
- **Uygulamalar**: [uygulama mağazası](Uygulamalar.md).
- **Yedekleme**, **Ağ**, **Ayarlar**: yedek depoları, planlar, ağlar, WireGuard, Tailscale, ters proxy, erişim anahtarları, kullanıcılar, kotalar, uyarılar, takvim, imajlar ve önyükleme ortamları.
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

## Konsollar

![Çalışan iş yüklerinin konsolları](images/tr/desktop-consoles.webp)

Her konsol ayrı penceredir; birden çok ekrana dağıtılabilir.

- **Ekran**, sanal makinenin çizdiğini ilk açılıştan itibaren gösterir. Konukta ağ veya program gerekmez.
- **Seri konsol / Kabuk**, sanal makinenin seri konsolu veya konteynerin kabuğudur. Sanal makinede bir şey görünmesi için sistem ilk seri portu kullanmalıdır (Linux'ta `console=ttyS0`).
- **Uzak masaüstü**, bilgisayarın ulaşabildiği bir RDP sunucusuna doğrudan bağlanır.

## Kurulum paketleri

```bash
scripts/package-desktop-linux.sh       # target/packages: .deb ve .AppImage
```

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-desktop-windows.ps1   # target\packages: .msi
```

Paketler imzalı değildir. Windows bu yüzden kurulumdan önce uyarır.

## Bilinmesi gereken sınırlar

- SPICE yoktur. Sanal makine ekranında ses, ortak pano ve USB aktarımı bulunmaz.
- Uzak masaüstünde ses, ortak pano ve sürücü paylaşımı yoktur.
- **Yeniden başlat** makineyi kapatıp açar. O ana kadar uygulama açık kalmalıdır.
- API'de kullanıcı listesi yoktur; kullanıcı adı yazılarak kapatılır.
- Tek makinenin güvenlik duvarı kuralları `whiterctl` veya açıklama dosyasıyla değiştirilir.
- Linux'ta girişin saklanması için GNOME Keyring veya KWallet gibi bir servis gerekir.
