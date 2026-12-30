# Başlangıç

[English](Getting-Started.md)

## Deneme

Yalnızca [Rust](https://rustup.rs) gerekir. Windows'ta ve Linux'ta çalışır. Makineler gerçekten çalışmaz, taklit edilir.

```bash
git clone https://github.com/serhatzahman/WhiteR-VE.git
cd WhiteR-VE
cargo run --release -p whiter-daemon --bin whiterd -- --dev
```

Sunucu programı `http://127.0.0.1:8443` adresini dinler, `admin` kullanıcısını oluşturur ve parolasını `data/whiterd/dev-admin-password.key` dosyasına yazar. Ardından ikinci bir pencerede masaüstü uygulamasını açıp giriş yapın:

```bash
cargo run --release -p whiter-desktop
```

![Masaüstü uygulamasının giriş ekranı](images/tr/desktop-login.webp)

Komut satırından denemek için:

```bash
cargo run --release -p whiter-cli --bin whiterctl -- login test --endpoint http://127.0.0.1:8443 -u admin
cargo run --release -p whiter-cli --bin whiterctl -- status
```

## Sunucuyu hazırlama

Boş bir bilgisayarda bunların hepsini [kurulum ISO'su](Kurulum.md) kendisi yapar. Sayfanın devamı, Linux'u zaten kurulu olan sunucular içindir.

Gerçek makineler için cgroups v2 kullanan bir Linux ile VT-x veya AMD-V destekleyen bir işlemci gerekir. Betik Ubuntu 24.04 LTS içindir; QEMU, LXC, Podman, ZFS ve gereken öbür programları kurar:

```bash
bash scripts/setup-ubuntu-dev.sh
cargo build --release
```

## Gerçek sanal makineler

Linux'ta `whiterd` kendiliğinden KVM kullanır. `/dev/kvm` erişimi, `qemu-system-x86_64`, `qemu-img`, OVMF ve korumalı makineler için `swtpm` gerekir.

```bash
whiterd --storage-pool hizli=/srv/nvme --storage-pool yavas=/srv/hdd --bridge vmbr0
```

- Yeni disklerin kopyalanacağı imajlar `<veri dizini>/images`, kurulum ve kurtarma ISO'ları `<veri dizini>/iso` klasörüne konur.
- `--bridge` ile verilen köprüler önceden var olmalıdır. VLAN için köprüde `vlan_filtering` açık olmalıdır; açık değilse konuk sistemler köprüdeki her VLAN'a erişebilir.
- Köprüler, PCI aktarımı ve SR-IOV için root yetkisi gerekir.
- `whiterd` yeniden başlarken makineler çalışmaya devam eder.
- Bulut imajından oluşturulan sanal makineler, sistemlerinin paket kaynaklarına ulaşabiliyorsa ilk açılışta QEMU konuk aracısını kendileri kurar. Adresleri o zaman web arayüzünün listelerinde görünür.
- Linux konuklarda `whiter-guest-agent` programını root olarak çalıştırın. Windows konuklara virtio-win içindeki QEMU konuk aracısını kurun.

## Servis olarak kurma

[`scripts/systemd`](https://github.com/serhatzahman/WhiteR-VE/tree/master/scripts/systemd) klasöründeki servis dosyaları, programlarla birlikte `whiter-ve` paketindedir. Paketi `scripts/package-server.sh` oluşturur; Debian ve Ubuntu'ya `apt install ./whiter-ve_<sürüm>_amd64.deb` ile kurulur. Ayarları `/etc/whiter/whiterd.env` dosyasına yazıp `systemctl enable --now whiterd` çalıştırın. `whiter-boot-check.timer` yalnızca önyükleme ortamı kullanan sunucularda açılmalıdır. [Güncelleme](Kurulum.md#güncelleme) de aynı yolla yapılır.

İlk `/etc/whiter/whiterd.env` şöyle olabilir:

```ini
WHITER_BIND=10.0.0.1:8443
WHITER_TLS_CERT=/etc/whiter/tls.crt
WHITER_TLS_KEY=/etc/whiter/tls.key
WHITER_VAULT_PASSPHRASE_FILE=/etc/whiter/vault-passphrase
WHITER_ADMIN_PASSWORD_FILE=/etc/whiter/first-password
WHITER_STORAGE_POOLS=hizli=/srv/nvme
```

- Bilgisayarın dışından erişilen her adres için sertifika gerekir. Kendinden imzalı olabilir: uygulamalar parmak izini bir kez gösterir, sonra yalnızca o sertifikayı kabul eder.
- `first-password` içindeki parola yalnızca ilk giriş içindir ve orada değiştirilir.
- Kasa parolasını ayrıca güvenli bir yerde saklayın. O olmadan kayıtlı gizli bilgiler okunamaz.
- Durdurma, yalıtma ve silme işlemleri ikinci bir yöneticinin onayını bekler. Tek yönetici varsa `WHITER_ALLOW_SELF_APPROVE_BREAKGLASS=true` kullanılır; kurulumda tek yönetici olduğunuzu söylerseniz kendiliğinden ayarlanır. O zaman kendi isteğinizi siz onaylarsınız: web arayüzünün isteğin yanında gösterdiği **Onayla** düğmesiyle, `whiterctl approvals approve` ile ya da doğrudan `whiterctl --approve-own` ile. Her kullanımı denetim kaydına geçer.
- Bütün seçenekleri `whiterd --help` gösterir.

## Sonraki adımlar

[Depolama](Depolama-ve-Aktarma.md), [ağlar](Aglar.md), [konteynerler ve stack'ler](Konteynerler-ve-Stackler.md), [yedekleme](Yedekleme.md) ve [birden çok sunucu](Kume.md).
