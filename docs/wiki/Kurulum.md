# ISO ile kurulum

[English](Installation.md)

ISO, boş bir bilgisayarı Debian 13 tabanlı bir WhiteR VE sunucusuna dönüştürür. Gereken her şey içindedir, kurulum sırasında internet gerekmez.

## Gerekenler

- UEFI'li, VT-x veya AMD-V destekleyen 64 bit bir bilgisayar, 4 GB bellek (8 GB ve üstü daha iyi) ve en az 16 GB'lık bir disk
- BIOS ayarlarında donanım sanallaştırması açık olmalıdır (Intel Virtualization Technology, VT-x veya SVM Mode). Birçok bilgisayar bu ayar kapalı satılır. Sunucu onsuz da çalışır, ama yalnızca konteyner ve uygulamalarla; durumu bir bildirimle söyler
- Kablolu ağ kartı
- **Secure Boot kapalı olmalıdır**, açıkken Debian ZFS'i yükleyemez
- 2 GB'lık bir USB bellek

[ISO'yu indirin](https://github.com/serhatzahman/WhiteR-VE/releases) ve USB belleğe [Rufus](https://rufus.ie) (sorduğunda **DD görüntüsü** seçin) veya balenaEtcher ile yazın. Sonra bilgisayarı USB bellekten başlatın.

## Sorular

1. Dil, klavye ve saat dilimi.
2. **Sistem diskleri.** Seçilen disklerdeki her şey silinir. Birden çok disk; ayna, RAID 10, RAID-Z1 veya RAID-Z2 olabilir. O zaman bir disk bozulsa da sunucu açılır. Ayna, en yavaş ve en küçük diski kadar hızlı ve büyüktür; yani bir sabit disk ile bir SSD birlikte iki sabit disk gibi çalışır. Listede bir disk eksikse [aşağıya](#sorun-çıkarsa) bakın.
3. Sunucunun adı, ağ kartı ve adresi. Uygulamalar sunucuyu bu adreste aradığı için sabit adres daha iyidir. Modemin o an verdiği adres önerilir. Modemin bu adresi başka bir cihaza vermediğinden emin olun.
4. `root` parolası ve bu parolayla SSH girişine izin verilip verilmeyeceği.
5. Tek yönetici olup olmadığınız. Birden çok yönetici varsa durdurma ve silme işlemlerini başka bir yönetici onaylar.
6. Sunucu var olan bir kümeye katılacaksa o kümenin kasa parolası.
7. Kullanıyorsanız Tailscale giriş anahtarı.
8. [Web arayüzünün](Web-Arayuzu.md) nereden açılabileceği: sunucunun bulunduğu ağdan mı, yoksa yalnızca Tailscale veya WireGuard üzerinden mi. Bu sonradan değiştirilebilir.

Hiçbir şey silinmeden önce bir özet gösterilir ve onayınız istenir. Son ekranda adres, `admin` kullanıcısının ilk parolası, kasa parolası ve sertifikanın parmak izi yazar. `root` bunları `/root/whiter-first-login.txt` dosyasında da bulur.

## İlk giriş

[Masaüstü uygulamasını](Masaustu-Uygulamasi.md) veya [Android uygulamasını](Android-Uygulamasi.md) açın, `https://<adres>:8443` adresini ve `admin` kullanıcısını yazın, parmak izini karşılaştırın. İlk parolanın değiştirilmesi gerekir. Uygulama kurmadan, tarayıcıdan bağlanmak [web arayüzü](Web-Arayuzu.md) sayfasında anlatılır.

Kasa parolasını başka bir yerde de saklayın. O olmadan kayıtlı gizli bilgiler okunamaz.

Sunucunun kendi ekranında adres ve bir Linux girişi görünür. O giriş yalnızca onarım içindir: `root` kullanıcısını ve kurulumda belirlediğiniz `root` parolasını ister. `admin` hesabı uygulamalara aittir, orada çalışmaz.

Gerçekten kurulan bir sunucu, her şeye yer olan tek bir projeyle (`default`) başlar. Kendi sınırları olan başka projeleri **Ayarlar > Projeler** altında oluşturursunuz.

## Ne nerede

| | |
| --- | --- |
| `rpool/ROOT/initial` | Sistem. Aynı zamanda ilk [önyükleme ortamıdır](Kume.md#sunucu-güncellemeleri) |
| `rpool/data` | `/var/lib/whiter`: veritabanı, imajlar |
| `rpool/log` | `/var/log`; sunucunun günlüğü de buradadır ve yeniden başlatınca kaybolmaz |
| `rpool/disks` | İş yüklerinin diskleri (`local` depolama havuzu) |
| `vmbr0` | Ağ kartının bağlı olduğu köprü. İş yükleri buraya gelen her VLAN'ı kullanabilir |
| `/etc/whiter/whiterd.env` | `whiterd` ayarları |

## Sunucuyu kapatma

Uygulamalardaki kapatma düğmesi, bilgisayarın güç düğmesi, `systemctl poweroff` ve `systemctl reboot` önce iş yüklerini düzgünce durdurur; bu beş dakikaya kadar sürebilir. Çalışmakta olanlar, sunucu açılınca yeniden başlatılır.

## Güncelleme

Yeni sürüm çıkınca uygulamalar haber verir. **Ayarlar > Sunucular** (web arayüzünde **Ayarlar > Sunucu**, telefonda **Menü > Sunucular**) altındaki **Kur** düğmesi veya `whiterctl update --install` sürümü indirip kurar. Servis yeniden başlar, **bütün iş yükleri çalışmaya devam eder**. Yalnızca o anda süren yedekleme ve taşıma gibi uzun işler yarıda kalır.

Yalnızca projenin imzasını taşıyan paketler kurulur. Sunucu günde bir kez GitHub'a yeni sürüm olup olmadığını sorar, kendisi hakkında bir şey göndermez. `/etc/whiter/whiterd.env` içindeki `WHITER_NO_UPDATE_CHECK=true` bunu kapatır.

0.6.0 öncesi sürümlerde bu düğme yoktur. İlk seferde ve internetsiz sunucularda `whiter-ve` paketini sunucuya kopyalayıp kurun:

```bash
apt install ./whiter-ve_0.10.0_amd64.deb
```

- Kümede sunucuları birer birer güncelleyin; `whiterctl status` sonuncuyu çevrimiçi gösterene kadar bekleyin.
- 0.1.0 ile kurulan sunucular da aynı yolla güncellenir. Paket `/usr/local/bin` içindeki programların yerini alır, ayarlar ve iş yükleri olduğu gibi kalır.
- Kendi paket kaynağınız varsa `apt update && apt upgrade`, WhiteR VE'yi Debian ile birlikte günceller. Nasıl kurulacağı [aşağıdadır](#kendi-paket-kaynağınız).
- Yeni çekirdek gibi Debian güncellemelerini sistemin bir kopyasına kurmak en güvenlisidir: masaüstü uygulamasında **Ayarlar > Sunucular > Önyükleme ortamları**. Sunucu kopyayı bir kez dener, çalışmazsa eskisine döner. `apt upgrade` de çalışır ama açık olan sistemi değiştirir.

Paket kaldırılırsa `/var/lib/whiter` içindeki iş yükleri ve `/etc/whiter` içindeki ayarlar silinmez.

## Soru sormadan kurulum

Etiketi `WHITERSETUP` olan bir bellekteki `answers.toml` dosyası bütün soruları yanıtlar. **Bu bellek takılıyken kurulum 15 saniye sonra kendiliğinden başlar ve diskleri siler**, onu başka bir iş için kullanmayın.

```toml
language = "tr"
keyboard = "trq"                # veya "trf"
timezone = "Europe/Istanbul"
hostname = "node-1"
root_password = "..."
only_administrator = true

[disks]
devices = ["/dev/nvme0n1"]
layout = "single"               # single, mirror, raid10, raidz1, raidz2

[network.fixed]                 # bu bölüm yoksa DHCP kullanılır
address = "192.168.1.10/24"
gateway = "192.168.1.1"
dns = ["192.168.1.1"]
```

Bütün seçenekler [İngilizce sayfada](Installation.md#without-questions) yazılıdır. Bozulan sistem diskinin nasıl değiştirileceği de [oradadır](Installation.md#replacing-a-system-disk).

## ISO'yu oluşturma

Root yetkisi olan bir Debian veya Ubuntu, internet ve yaklaşık 12 GB boş yer gerekir. Programlar Ubuntu 24.04 veya Debian 13'te derlenmelidir.

```bash
sudo apt install debootstrap debian-archive-keyring curl binutils dpkg-dev
scripts/package-server.sh                 # target/packages: whiter-ve_<sürüm>_amd64.deb
sudo scripts/build-whiter-iso.sh          # target/packages: .iso ve .sha256
```

ISO, ZFS'i derlenmiş bir çekirdek modülü olarak içerir. ZFS (CDDL) ile Linux (GPL) lisanslarının birlikte dağıtıma izin vermediği görüşü yaygındır. ISO'yu herkese açık yayımlamadan önce hukuki görüş alın. Kendi bilgisayarlarınız için oluşturmanızda sorun yoktur.

## Kendi paket kaynağınız

`scripts/package-repository.sh`, paketleri `apt`'nin anladığı bir klasöre koyar ve listeyi sizin anahtarınızla imzalar. Klasörü herhangi bir web sunucusu sunabilir.

```bash
gpg --quick-generate-key "WhiteR VE packages" ed25519 sign 3y
WHITER_APT_KEY="WhiteR VE packages" WHITER_APT_URL=https://paketler.example.com \
    scripts/package-repository.sh ~/paketler target/packages/whiter-ve_*.deb
```

Betiğin adını yazdığı iki dosya her sunucuya bir kez kopyalanır. `WHITER_APT_DIR=~/paketler` bunları yeni ISO'ya da koyar. **Özel anahtarı ele geçiren biri bu sunuculara istediğini kurabilir**, onu sunuculardan ayrı bir yerde saklayın.

## Sorun çıkarsa

- Kurulum sırasında Alt+F2 bir kabuk açar. Ne olduğu `/run/whiter-installer.log` dosyasında yazar.
- ISO menüsündeki **Onarım kabuğu**, ZFS'li bir sistem başlatır. Kurulu sistemi `zpool import -R /mnt rpool` ile açtıysanız yeniden başlatmadan önce `zpool export rpool` yazın, yoksa sunucu açılmaz.
- Ekran siyah kalırsa menüden **Basit grafikle kur** seçeneğini deneyin.
- **Bir disk listede yok.** O zaman BIOS onu gizliyordur. BIOS ayarlarında SATA kipi olarak RAID veya Intel RST yerine AHCI seçin, VMD'yi kapatın ve M.2 yuvasının açık olduğundan emin olun.
- **Sanal makineler başlamıyor ve bir bildirim donanım sanallaştırmasının kapalı olduğunu söylüyor.** BIOS ayarlarında Intel Virtualization Technology (VT-x) veya SVM Mode seçeneğini açın (çoğunlukla Advanced > CPU Configuration altındadır) ve yeniden başlatın.
- **Web arayüzü yalnızca VPN üzerinden açıldığını söylüyor.** Varsayılan budur. Sunucuda `whiterctl web access lan` yazarsanız sunucunun bulunduğu ağa da açılır.

## Bilinmesi gereken sınırlar

- Eski BIOS kipinde ve Secure Boot açıkken kurulum yapılamaz.
- Sistem diskleri şifrelenmez. İş yüklerinin diskleri şifrelenebilir.
- Wi-Fi desteklenmez.
- NFS yalnızca sürüm 4 ile bağlanır. Sürüm 3'ün istediği `rpcbind`, ağdan erişilebilir olacağı için kapalıdır.
- Takas alanı (swap) yoktur. Sunucunun kendisi için biraz bellek bırakın.
