<p align="center"><img src="docs/wiki/images/logo.webp" alt="WhiteR VE" width="520"></p>

<p align="center">Kendi sunucularınızda sanal makine, konteyner ve Compose stack'i.<br>Gerçek uygulamalardan, kendi VPN'iniz üzerinden tarayıcıdan da yönetilir.</p>

[![Lisans: Apache-2.0](https://img.shields.io/badge/Lisans-Apache--2.0-blue.svg)](LICENSE)
![Rust 2024](https://img.shields.io/badge/Rust-2024-b7410e.svg)
![Linux](https://img.shields.io/badge/Sunucu-Linux-333333.svg)
![Windows, Linux, Android](https://img.shields.io/badge/Uygulamalar-Windows%20%7C%20Linux%20%7C%20Android-555555.svg)

*English: [README.md](README.md)*

[![Bir kümenin genel görünümü](docs/wiki/images/tr/desktop-overview.webp)](docs/wiki/Masaustu-Uygulamasi.md)

WhiteR VE, Proxmox VE benzeri bir sanallaştırma platformudur. Sunucu programı `whiterd` ile Windows ve Linux uygulaması Rust, Android uygulaması Kotlin ile yazılmıştır. `whiterd` içinde, yalnızca Tailscale veya WireGuard üzerinden açılan küçük bir [web arayüzü](docs/wiki/Web-Arayuzu.md) de vardır.

## Resimler

<table>
<tr>
<td width="50%" align="center"><a href="docs/wiki/images/tr/desktop-topology.webp"><img src="docs/wiki/images/tr/desktop-topology.webp" alt="Çalışan makineyi başka sunucuya sürükleyip taşıma"></a><br><sub>Çalışan makineyi başka sunucuya sürükleyip taşıma</sub></td>
<td width="50%" align="center"><a href="docs/wiki/images/tr/desktop-backup.webp"><img src="docs/wiki/images/tr/desktop-backup.webp" alt="Yedekler ve geri yükleme noktaları"></a><br><sub>Yedekler ve geri yükleme noktaları</sub></td>
</tr>
<tr>
<td width="50%" align="center"><a href="docs/wiki/images/tr/desktop-create-vm.webp"><img src="docs/wiki/images/tr/desktop-create-vm.webp" alt="Sanal makine oluşturma"></a><br><sub>Sanal makine oluşturma</sub></td>
<td width="50%" align="center"><a href="docs/wiki/images/tr/desktop-network-traffic.webp"><img src="docs/wiki/images/tr/desktop-network-traffic.webp" alt="Güvenlik duvarının canlı trafiği"></a><br><sub>Güvenlik duvarının canlı trafiği</sub></td>
</tr>
</table>

<table>
<tr>
<td width="50%" align="center"><a href="docs/wiki/images/tr/web-overview.webp"><img src="docs/wiki/images/tr/web-overview.webp" alt="Tarayıcıda genel bakış"></a><br><sub>Tarayıcıda genel bakış</sub></td>
<td width="50%" align="center"><a href="docs/wiki/images/tr/web-topology.webp"><img src="docs/wiki/images/tr/web-topology.webp" alt="Tarayıcıda topoloji"></a><br><sub>Tarayıcıda topoloji</sub></td>
</tr>
</table>

<table>
<tr>
<td width="25%" align="center"><a href="docs/wiki/images/tr/phone-overview.webp"><img src="docs/wiki/images/tr/phone-overview.webp" alt="Genel Bakış"></a><br><sub>Genel Bakış</sub></td>
<td width="25%" align="center"><a href="docs/wiki/images/tr/phone-approval.webp"><img src="docs/wiki/images/tr/phone-approval.webp" alt="Bir isteği onaylama"></a><br><sub>Bir isteği onaylama</sub></td>
<td width="25%" align="center"><a href="docs/wiki/images/tr/phone-workloads.webp"><img src="docs/wiki/images/tr/phone-workloads.webp" alt="İş yükleri"></a><br><sub>İş yükleri</sub></td>
<td width="25%" align="center"><a href="docs/wiki/images/tr/phone-network.webp"><img src="docs/wiki/images/tr/phone-network.webp" alt="Ağ"></a><br><sub>Ağ</sub></td>
</tr>
</table>

Resimlerde örnek veriler vardır. Daha fazlası [belgelerde](docs/wiki/Ana-Sayfa.md).

## Özellikler

- **Kurulum**: boş bir bilgisayarı, bir veya birkaç diskte ZFS kullanan bir sunucuya dönüştüren ISO; sorarak veya sormadan kurar. Yeni sürüm tek tıkla kurulur, bu sırada bütün iş yükleri çalışmaya devam eder.
- **İş yükleri**: UEFI, vTPM, cloud-init ve PCI aktarımı olan KVM makineleri; sunucunun USB aygıtlarını kullanabilen yetkisiz LXC konteynerleri; Podman ile Compose stack'leri. Etiket ve notlarla düzenlenir, birkaçına birden iş yaptırılır. Sunucu yeniden başlayınca seçtiğiniz sırayla açılırlar, kendilerine verilenden fazla işlemci kullanmazlar ve silindiklerinde birkaç gün geri dönüşüm kutusunda beklerler.
- **Uygulama mağazası**: Nextcloud, Jellyfin, Home Assistant, Immich, Pi-hole ve 14 uygulama daha birkaç soruyla kurulur. Yeni sürüm çıkınca haber verir, çalışmayan güncellemeyi kendiliğinden geri alır.
- **Depolama**: klasör, ZFS, LVM-thin ve Ceph RBD; ayrıca sunucunun kendiliğinden bağladığı, NAS üzerindeki NFS ya da SMB klasörleri ve iSCSI diskleri. Diskler büyütülür, makine çalışırken aralarında taşınır. Havuzun ne zaman dolacağı tahmin edilir. İkinci bir disk havuzu aynaya çevirir, bozulan disk her şey çalışırken değiştirilir, havuzlar her ay baştan sona okunur.
- **Paylaşılan klasörler**: Windows, macOS ve telefonlar için ağ sürücüsü; içindeki film ve fotoğrafları uygulamalar da kullanır. Sanal makine böyle bir klasörü ağ olmadan doğrudan alır.
- **Geçiş**: VMware, Proxmox VE ve Hyper-V'den içe aktarma.
- **Ağ**: iki ağ kartını tek kart gibi kullanma, VLAN, VXLAN, otomatik adres ve adlar, canlı trafik gösteren güvenlik duvarı, WireGuard, Tailscale ve Headscale, Let's Encrypt kullanan ters proxy.
- **Küme**: canlı taşıma, yüksek erişilebilirlik, iki sunuculu kümenin birini kaybedebilmesini sağlayan tanık, yük dengeleme, gereksiz sunucuları kapatma, bütün sunucuları sırayla güncelleme ve bir yer kaybedildiğinde diğer yerdeki kopyaları sırayla başlatan planlar.
- **Anlık görüntü ve grafikler**: birkaç saniyede eski bir ana dönme, o andan yeni iş yükü oluşturma ve bir yıla kadar kullanım geçmişi.
- **Yedekleme**: şifreli, yalnızca yeni olanı saklar, çalışan makinede yalnızca değişeni okur; anında geri yükleme, kendiliğinden deneme, tek dosya alma, başka yere veya Amazon S3, Backblaze B2 gibi bir buluta kopya. Her iş yükünün ne kadar korunduğunu bir puan gösterir; birden şifrelenmiş gibi görünen yedek için uyarı gelir. Kendi bilgisayarlarınızın dosyaları da aynı depolara yedeklenir.
- **Bildirimler**: Google hizmeti olmadan telefona; ayrıca masaüstü uygulamasına, e-postaya, Telegram, Discord, Slack, ntfy veya Gotify'a.
- **Elektrik kesintisi**: UPS'in aküsü bitmeden düzgünce kapanma.
- **Güvenlik**: ikinci adımla, geçiş anahtarıyla (passkey), Google, Microsoft ya da şirket hesabıyla veya Active Directory gibi bir dizinle giriş; yok edici işlemleri ikinci bir yönetici onaylar, her değişiklik imzalı denetim kaydına geçer ve istenirse bir kayıt sunucusuna da gönderilir, gizli bilgiler şifreli kasada durur, projeler birbirinden ayrıdır.
- **Sunucu bakımı**: disklerden yedeklere kadar neyin yolunda olmadığını puanla söyleyen sağlık kontrolü, sunucu onlarla açılmazsa kendiliğinden geri alınan işletim sistemi güncellemeleri ve size yardım edecek kişi için içinde gizli bilgi olmayan destek paketi.
- **Otomasyon**: `whiterctl`, YAML açıklamaları, Terraform ve OpenTofu sağlayıcısı, yapay zekâ asistanları için MCP sunucusu.
- **Uygulamalar**: Türkçe ve İngilizce, siyah ve beyaz tema, ses ve ortak panolu ekran, kabuk ve uzak masaüstü. Telefon uygulamasında WireGuard hazır gelir.
- **Web arayüzü**: iş yükleri, konsollar, depolama, yedekler, ağlar, kullanıcılar ve uygulama mağazası, hiçbir şey kurmadan tarayıcıda.

## Parçalar

```mermaid
flowchart LR
    D["Masaüstü uygulaması"] --> API
    A["Android uygulaması"] --> API
    C["whiterctl, Terraform"] --> API
    M["Yapay zekâ (MCP)"] --> API
    subgraph H["Linux sunucu"]
        API["whiterd"] --> V["KVM / QEMU"]
        API --> L["LXC"]
        API --> P["Podman Compose"]
        API --> S["Depolama ve yedekler"]
        API --> N["Ağlar ve güvenlik duvarı"]
    end
    API <--> O["Kümenin öbür sunucuları"]
```

## Deneme

Yalnızca [Rust](https://rustup.rs) gerekir. Windows'ta ve Linux'ta çalışır. Makineler taklit edilir.

```bash
git clone https://github.com/serhatzahman/WhiteR-VE.git
cd WhiteR-VE
cargo run --release -p whiter-daemon --bin whiterd -- --dev
```

Web arayüzü `http://127.0.0.1:8443` adresinde açılır. Masaüstü uygulaması için ikinci bir pencerede:

```bash
cargo run --release -p whiter-desktop
```

`http://127.0.0.1:8443` adresine `admin` kullanıcısı ve `data/whiterd/dev-admin-password.key` dosyasındaki parolayla girin. Gerçek makine çalıştırmak için [ISO'yu indirip](https://github.com/serhatzahman/WhiteR-VE/releases) [sunucuyu kurun](docs/wiki/Kurulum.md) veya [elinizdeki Linux'u hazırlayın](docs/wiki/Baslangic.md).

## Belgeler

| | |
| --- | --- |
| [ISO'dan kurulum](docs/wiki/Kurulum.md) | [Yedekleme](docs/wiki/Yedekleme.md) |
| [Başlangıç](docs/wiki/Baslangic.md) | [Otomasyon](docs/wiki/Otomasyon.md) |
| [Depolama ve içe aktarma](docs/wiki/Depolama-ve-Aktarma.md) | [Masaüstü uygulaması](docs/wiki/Masaustu-Uygulamasi.md) |
| [Uygulama mağazası](docs/wiki/Uygulamalar.md) | [Bildirimler](docs/wiki/Bildirimler.md) |
| [Konteynerler ve stack'ler](docs/wiki/Konteynerler-ve-Stackler.md) | [Android uygulaması](docs/wiki/Android-Uygulamasi.md) |
| [Ağlar](docs/wiki/Aglar.md) | [Geliştirme](docs/wiki/Gelistirme.md) |
| [Küme](docs/wiki/Kume.md) | [Ana sayfa](docs/wiki/Ana-Sayfa.md) |
| [Anlık görüntüler ve grafikler](docs/wiki/Anlik-Goruntu-ve-Grafikler.md) | [Web arayüzü](docs/wiki/Web-Arayuzu.md) |
| [Paylaşılan klasörler](docs/wiki/Paylasilan-Klasorler.md) | [Kullanıcılar ve giriş](docs/wiki/Kullanicilar.md) |
| [Elektrik kesintisi](docs/wiki/Elektrik-Kesintisi.md) | [Sunucu bakımı](docs/wiki/Sunucu-Bakimi.md) |
| [Bilgisayarlarınızın yedeği](docs/wiki/Bilgisayar-Yedekleri.md) | |

## Durum

Sunucu, web arayüzü, komut satırı, masaüstü uygulaması ve Android uygulaması çalışıyor ve gerçek sanal makineler, konteynerler ve ağlarla da denendi. Debian 13 tabanlı kurulum ISO'su sanal bilgisayarlarda ve şimdiye kadar bir gerçek bilgisayarda (bir masaüstü bilgisayar) kuruldu ve çalışıyor; orada sanal makineler, konteynerler, yedekler ve uygulamalar denendi. 0.9.0 ile gelen sunucu bakımı işlemleri (havuzun diskleri, geri dönüşüm kutusu, işlemci sınırları, iki ağ kartının tek kart gibi çalışması, LDAP dizini ile giriş) gerçek diskler, kartlar ve bir OpenLDAP sunucusu bulunan bir sanal bilgisayarda denendi. Gerçek bilgisayarda sağlık denetimi, havuzun düzenli denetimi, geri dönüşüm kutusu, işlemci sınırları, başlatma sırası, sanal makineye USB aygıtı verme ve bir Windows bilgisayarın yedeği denendi; ayna kurma, iki ağ kartının tek kart gibi çalışması ve gerçek bir Active Directory alanı denenmedi. 0.10.0 ile gelenlerden sunucunun bir klasörünü Debian kurulu bir sanal makineye verme, konteynere USB aygıtı verme, bekleyen güncellemelerin sayısı ve web arayüzünün yeni sayfaları gerçek bilgisayarda denendi. NFS ve SMB klasörleri ile iSCSI diskleri bir sanal bilgisayarın içindeki sunuculara karşı denendi, gerçek bir NAS ile henüz denenmedi; tanık tek bilgisayardaki üç sunucuyla denendi. Geçiş anahtarları testlerde yazılımdan bir anahtarla denendi, bir tarayıcı ve gerçek bir anahtarla henüz denenmedi. WhiteR VE yeni bir projedir ve gerçek bir işletmede kullanılmamıştır. ISO, [ön sürüm olarak indirilebilir](https://github.com/serhatzahman/WhiteR-VE/releases). Windows ve Linux masaüstü uygulamasının, Android uygulamasının ve Windows ile Linux için `whiterctl` komut satırı programının hazır paketleri de aynı sayfadadır.

## Lisans

[Apache License 2.0](LICENSE)
