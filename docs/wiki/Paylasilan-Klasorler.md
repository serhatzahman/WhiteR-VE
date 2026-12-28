# Paylaşılan klasörler

[English](Shared-Folders.md)

Paylaşılan klasör, sunucudaki bir klasörü aynı anda birden çok işe açar: Windows, macOS, Linux ve telefonlar onu ağ sürücüsü olarak açar, Jellyfin gibi uygulamalar da aynı klasörü kullanır. Ağ sürücüsüne kopyaladığınız film hemen Jellyfin'de görünür.

![Paylaşılan klasörler ve ağ sürücüsü hesapları](images/tr/desktop-shares.webp)

## Oluşturma

Masaüstü uygulamasında **Ayarlar > Paylaşılan klasörler**, web arayüzünde **Depolama > Paylaşılan klasörler**, telefonda **Menü > Paylaşılan klasörler** altındadır. Komut satırıyla:

```bash
whiterctl shares set-account anna                          # parola sorar
whiterctl shares save filmler --project ev --open --account anna
whiterctl shares save fotolar --project ev --path /mnt/disk2/fotolar --account anna --read-only
whiterctl shares list
```

- Klasör yolu verilmezse sunucu `/srv/whiter` içinde yeni bir klasör oluşturur. Var olan klasörler `/srv`, `/mnt` veya `/media` altında olmalıdır; kendi diskinizi oraya bağlayın.
- **Herkes yazabilsin** (`--open`) klasörün izinlerini değiştirir. Uygulamalar kendi kullanıcı numaralarıyla çalıştığı için çoğu buna ihtiyaç duyar.
- Ağ sürücüsü hesapları yalnızca bunun içindir, WhiteR VE'ye giriş yapamaz.

## Ağ sürücüsü olarak açma

| | |
| --- | --- |
| Windows | Dosya Gezgini'nin adres çubuğuna `\\192.168.1.10\filmler` yazın veya **Ağ sürücüsüne bağlan** deyin |
| macOS | **Finder > Git > Sunucuya Bağlan**, `smb://192.168.1.10/filmler` |
| Linux | Dosya yöneticisinde `smb://192.168.1.10/filmler` |
| Telefon | SMB bilen herhangi bir dosya yöneticisi |

Sürücü, sunucunun 445 numaralı portunu kullanır. Bilgisayarlar bu porta ulaşabilmelidir; sunucuda güvenlik duvarı varsa orada da izin verin. Bu portu internete açmayın. Dışarıdan WireGuard veya Tailscale ile bağlanın.

## Uygulamalarda

[Uygulama mağazasındaki](Uygulamalar.md) Jellyfin, Navidrome, Audiobookshelf ve benzerleri kurulurken paylaşılan klasör sorar. Kendi Compose dosyanızda klasör dış birim (external volume) olarak yazılır:

```yaml
services:
  player:
    image: docker.io/jellyfin/jellyfin:10
    volumes: ["filmler:/media:ro"]
volumes:
  filmler: { external: true, name: filmler }
```

Bir stack yalnızca kendi projesinin klasörlerini kullanabilir.

## Sunucuda gerekenler

0.6.0 ve sonraki ISO'larla kurulan sunucularda her şey hazırdır. Diğerlerinde ağ sürücüleri için `apt install samba` gerekir. Debian bu durumda kendi dosya sunucusunu da başlatır; onu kapatın: `systemctl disable --now smbd nmbd`. Klasörlerin yeri `--share-dir` (`WHITER_SHARE_DIR`) ve `--share-root` (`WHITER_SHARE_ROOTS`) ile değişir.

## Bilinmesi gereken sınırlar

- **İş yüklerinin yedekleri paylaşılan klasörlerin içindekileri kapsamaz.** Başka bir şey de onları kopyalamaz.
- Klasör tek bir sunucuya aittir. Onu kullanan stack başka sunucuya taşınamaz.
- Klasörler Windows'un ağ görünümünde kendiliğinden çıkmaz. Adresi yazın.
- Klasörün dışına çıkan bağlantılar izlenmez. Çok eski aygıtların SMB 1 sürümü desteklenmez.
- Paylaşılan klasör silinince dosyalar sunucuda kalır.
