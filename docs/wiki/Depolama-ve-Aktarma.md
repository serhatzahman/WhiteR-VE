# Depolama, şablonlar ve içe aktarma

[English](Storage-and-Imports.md)

## Depolama havuzları

![Bir sunucunun diskleri, depolama havuzları ve önyükleme ortamları](images/tr/desktop-hosts.webp)

`--storage-pool AD=KONUM` şu konumları kabul eder:

| Konum | Depolama | Bağlı kopya |
| --- | --- | --- |
| `/srv/nvme` | Klasörde qcow2 dosyaları (NFS olabilir) | var |
| `zfs:tank/whiter` | Her disk için bir zvol | ZFS clone |
| `lvmthin:vg0/thin` | Her disk için bir ince birim | ince anlık görüntü |
| `rbd:vms`, `rbd:kullanici@vms` | Her disk için bir Ceph RBD imajı | RBD clone |
| `shared:/mnt/ortak` | Kümedeki bütün sunucuların bağladığı klasör | var |

Havuzlar önceden var olmalıdır. Klasör dışındakiler root yetkisi ister. Diskler, makine çalışırken bir havuzdan öbürüne taşınabilir.

## Şablonlar ve kopyalar

- Kapalı bir makine şablona dönüştürülebilir. Bu geri alınamaz; şablon yalnızca kopyalanır veya silinir. Önce konuk sistemi genelleştirin (`cloud-init clean`, `sysprep`), yoksa bütün kopyalar aynı makine kimliğini taşır.
- Şablondan alınan kopyalar disk alanını paylaşır. Şifreli diski veya vTPM'i olan makineler kopyalanamaz.
- Kopyalama, içe aktarma ve indirme arka planda görev olarak yürür. `whiterd` yeniden başlarsa yarım kalan iş silinip baştan başlatılmalıdır.

## Kütüphane ve katalog

![Kütüphane ve doğrulanmış katalog](images/tr/desktop-images.webp)

İmajlar, ISO'lar, konteyner şablonları ve stack arşivleri kütüphanede durur. Yöneticiler uygulamadan veya API ile dosya yükleyebilir. Katalogdan indirilen her dosya, kütüphanede görünmeden önce SHA-256 özetiyle doğrulanır.

- `--catalog` JSON dosyasından kendi kayıtlarınızı ekler.
- `--catalog-mirror` dosyaları kendi klasörünüzden veya adresinizden alır.
- `--air-gapped` internetten indirmeyi tamamen kapatır.

## Başka sistemlerden geçiş

Dosyaları içe aktarma klasörünün altına koyun. `POST /imports/inspect` ne bulunduğunu gösterir, `POST /imports` dönüştürür.

| Kaynak | Dosyalar |
| --- | --- |
| VMware | `.ova`, `.ovf` veya `.vmx`; son ikisinin yanında `.vmdk` diskleri |
| Proxmox VE | `vzdump` yedeği (`.vma`, `.vma.zst`, `.vma.gz`) veya `.conf` ile `.raw` ya da `.qcow2` diskleri |
| Hyper-V ve diğerleri | Tek `.vhdx`, `.vhd`, `.vdi`, `.qcow2` veya `.raw` disk; işlemci, bellek ve donanım yazılımı elle verilir |

`POST /imports/esxi` makineyi doğrudan ESXi veya vCenter'dan alır. Parola kasadan okunur.

- Makineler kaynakta kapalı ve anlık görüntüsüz olmalıdır.
- Virtio kullanmayan konuklara, değişiklik gerekmeden açılsınlar diye SATA disk ve Intel ağ kartı verilir. Virtio sürücüleri kurulduktan sonra değiştirilebilir.
- UEFI değişkenleri ve vTPM içeriği aktarılmaz. BitLocker kurtarma anahtarını sorar.
- Şifreli veya parçalı Hyper-V diskleri ile LZO ile sıkıştırılmış yedekler kabul edilmez.
