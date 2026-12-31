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

Bu havuzlar önceden var olmalıdır. Klasör dışındakiler root yetkisi ister. Diskler, makine çalışırken bir havuzdan öbürüne taşınabilir.

### Boş bir diskten yeni havuz

Hiçbir şeyin kullanmadığı bütün bir disk, sunucuda elle iş yapmadan ZFS havuzuna dönüşür:

- Web arayüzünde: **Depolama > Disk ekle**.
- Komut satırında: `whiterctl disks` boştaki diskleri listeler, `whiterctl disks use sdb --name tank` bunlardan birinden `tank` havuzunu oluşturur. Boş olmayan bir disk için `--erase` de gerekir ve üzerindeki her şey silinir.

Yalnızca bağlı olmayan, hiçbir havuza ait olmayan ve en az 8 GB olan diskler sunulur. Ardından sunucunun servisi havuzu kullanmak için yeniden başlar; bu birkaç saniye sürer. İş yükleri çalışmaya devam eder, uygulamalar kendiliğinden yeniden bağlanır. Yedekleme gibi uzun bir iş sürerken başlatılmaz.

Böyle bir disk sunucu açılırken yerinde değilse sunucu o havuz olmadan açılır; bunu bir bildirimle ve [sağlık denetiminde](Sunucu-Bakimi.md#sağlık-denetimi) söyler. Masaüstü ve Android uygulamaları henüz disk ekleyemez.

### NAS ya da başka bir sunucunun depolaması

Sunucu, başka bir bilgisayarın **NFS** ya da **SMB** ile sunduğu klasörü şimdi ve her yeniden başlatmada bağlar; iş yüklerinin diskleri bu klasörde durabilir:

- Web arayüzünde: **Depolama > Ağ depolaması > Klasör ekle**. Masaüstü uygulaması bir sunucunun klasörlerini ve karşı tarafın yanıt verip vermediğini **Ayarlar > Sunucular** altında listeler.
- Komut satırında:

```bash
whiterctl folders                                             # bağlı olanlar ve sunucunun yanıt verip vermediği
whiterctl folders add nas --kind nfs --address 10.0.0.9 --path /volume1/machines --pool
whiterctl folders add media --kind smb --address 10.0.0.9 --path media --username whiter
whiterctl folders remove nas
```

Klasör `/mnt/whiter/AD` konumuna bağlanır. `--pool` ile aynı adla bir depolama havuzu da olur; `--shared` ile kümenin bütün sunucularının kullandığı bir havuz olur ve iş yükleri diskleri kopyalanmadan sunucular arasında taşınır. Bunun için aynı klasörü her sunucuya ekleyin. SMB hesabının parolası yalnızca root'un okuyabildiği bir dosyada tutulur.

Bir sunucunun **iSCSI** ile sunduğu disk, sunucunun boş diskleri arasına katılır ve içindeki bir disk gibi havuza dönüşür:

- Web arayüzünde: **Depolama > Ağ depolaması > Sunucuya bağlan**.
- Komut satırında:

```bash
whiterctl iscsi                                               # bu sunucunun adı ve oturum açtığı yerler
whiterctl iscsi discover 10.0.0.9
whiterctl iscsi login 10.0.0.9 iqn.2004-04.com.nas:machines   # hesap isteyen sunucu için --username (CHAP)
whiterctl disks use sdc --name san
```

0.10.0 ve sonraki ISO ile kurulan sunucularda gerekenler hazırdır. Diğerlerinde: `apt install nfs-common cifs-utils open-iscsi`. Sunucu açılırken karşı taraf yoksa sunucu o havuz olmadan açılır ve sağlık denetimi bunu bildirir. Karşı taraf yeniden yanıt verince havuzu geri almak için sunucunun hizmetini yeniden başlatın (`systemctl restart whiterd`, iş yükleri çalışmayı sürdürür). Karşı taraf sunucu çalışırken giderse klasörü bağlı değil, havuzu çevrimdışı görünür; karşı taraf yeniden yanıt verince ikisi de kendiliğinden geri gelir. Masaüstü ve Android uygulamaları bunları henüz ekleyemez.

### Ne zaman dolacak?

En az üç günlük kayıt biriktikten sonra her havuzun altında **Bu hızla yaklaşık 12 gün içinde dolar** gibi bir tahmin görünür. 14 gün veya daha azı kaldığında [bildirim](Bildirimler.md) gelir. `whiterctl storage` aynısını komut satırında gösterir, web arayüzündeki **Depolama** sayfasında geçmişin grafiği de vardır.

Tahmin son günlerdeki artışa dayanır. Bir kerelik büyük kopyalama veya silme onu pek değiştirmez, ama yarın ne yapacağınızı bilemez.

## Şablonlar ve kopyalar

- Kapalı bir makine şablona dönüştürülebilir. Bu geri alınamaz; şablon yalnızca kopyalanır veya silinir. Önce konuk sistemi genelleştirin (`cloud-init clean`, `sysprep`), yoksa bütün kopyalar aynı makine kimliğini taşır.
- Şablondan alınan kopyalar disk alanını paylaşır. Şifreli diski veya vTPM'i olan makineler kopyalanamaz.
- Makine çalışırken bir [anlık görüntüsünden](Anlik-Goruntu-ve-Grafikler.md) kopya alınabilir. Konteyner ve stack'ler de [aynı şekilde](Konteynerler-ve-Stackler.md#yönetim) kopyalanır.
- Kopyalama, içe aktarma ve indirme arka planda görev olarak yürür. `whiterd` yeniden başlarsa yarım kalan iş silinip baştan başlatılmalıdır.

## Disk büyütme

Uygulamalardaki **Diski büyüt** veya `whiterctl workloads grow 120 --disk disk0 --size 80` diski büyütür. Sanal makine çalışmaya devam edebilir. Sonra konuk sistemde bölümü ve dosya sistemini genişletin: katalogdaki imajlar bunu bir sonraki açılışta kendileri yapar, Windows'ta **Disk Yönetimi** kullanılır. Diskler küçültülemez. ZFS, LVM veya Ceph üzerindeki şifreli diskler için makine kapalı olmalıdır.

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
