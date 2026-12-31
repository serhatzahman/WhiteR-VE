# Sunucu bakımı

[English](Looking-After-a-Host.md)

Sunucu kurulduktan sonra onu sağlıklı tutan şeyler: Neyin eksik olduğunu söyleyen sağlık denetimi, aynalanabilen ve değiştirilebilen diskler, yanlışlıkla silinenler için geri dönüşüm kutusu ve fazla kaynak alan iş yükleri için sınırlar.

## Sağlık denetimi

Web arayüzünde **Ayarlar > Sağlık denetimi** her sunucuya 100 üzerinden puan verir. Yanlış giden veya henüz ayarlanmamış ne varsa en kötüsü başta olacak şekilde listeler ve her birinin düzeltileceği yere bağlantı verir. Genel bakış sayfası kümenin en düşük puanını gösterir.

```bash
whiterctl checkup                     # başka sunucu için --node host-2
```

Baktıkları: BIOS'ta sanallaştırma, havuzların durumu ve yedekliliği, en son ne zaman denetlendikleri, disklerin sağlığı ve sıcaklığı, ilk parola, ikinci adım (2FA), yedekleme planları ve her iş yükünün planı olup olmadığı, başka yerdeki yedek deposu, en yeni yedeklerin yaşı, çevrimdışı veya dolmak üzere olan depolama, bütünüyle eksik olan depolama havuzu, işletim sistemi güncellemeleri, e-posta, UPS, web arayüzünü kimin açabildiği ve yeni sürümler.

## İşletim sistemi güncellemeleri

**Ayarlar > Sunucu**, her sunucu için kaç Debian güncellemesinin beklediğini ve kaçının güvenlik açığı kapattığını gösterir; sağlık denetimi de bunları sayar. **Kur**, çalışan sistemin kopyasını alır, güncellemeleri kopyaya kurar ve sunucu bir sonraki yeniden başlatmada kopyayı kullanır. Sunucu iki dakika içinde düzgün açılmazsa kendiliğinden önceki sisteme döner. Sistemi ZFS üzerinde olmayan sunucuda böyle kopyalar yoktur ve yalnızca sayı görünür: orada `apt full-upgrade` ile kurun. Sunucu, Debian'a günde bir kez sorar; bunun için paket sunucularına ulaşabilmelidir. Masaüstü uygulaması aynı sayıyı **Ayarlar > Sunucular** altında gösterir ve güncellemeleri aynı sayfadaki yeni bir önyükleme ortamı ile kurar.

## Yardım edecek kişi için dosya

**Ayarlar > Sağlık denetimi > Destek paketi** veya `whiterctl support-bundle sunucu.tar.gz` tek bir dosya yazar: Sunucunun günlükleri, disklerinin ve ağının durumu, sağlık denetiminin bulduğu şeyler. İçinde parola ve anahtar yoktur. Ama adresler ile disk, sunucu ve iş yükü adları vardır; birine göndermeden önce içine bakın.

## Havuzun diskleri

**Depolama > Diskler** her ZFS havuzunu diskleriyle, hatalarıyla ve son denetimiyle gösterir.

```bash
whiterctl pools                                  # sunucunun bütün havuzları
whiterctl pools show rpool                       # diskleri
whiterctl disks                                  # hiçbir şeyin kullanmadığı diskler ve kimlikleri
whiterctl pools mirror rpool ata-Samsung_SSD_870_S5Y1 # tek diskli havuza ikinci disk
whiterctl pools replace tank sdb ata-WDC_WD40_K7  # bozulan diskin yerine yenisi
whiterctl pools detach tank sdc                  # diski aynadan çıkar
whiterctl pools check tank                       # her şeyi oku, sağlama toplamlarını karşılaştır
whiterctl pools monthly tank on                  # bunu her ay yap
```

- **Ayna (mirror)**: Tek diskli havuza ikinci disk eklenir; bundan sonra ikisinden biri bozulsa da havuz yaşar. Yeni disk en az eskisi kadar büyük olmalıdır. Kopyalama arka planda yapılır, her şey çalışmaya devam eder.
- **Sunucunun açıldığı disk**: Sistem havuzuna ayna eklenince önyükleyicinin bulunduğu küçük bölüm de kopyalanır; sunucu iki diskten de açılabilir.
- **Değiştirme**: Yeni diski takın, değiştirin, kopyalama bitince eskisini çıkarın. Boş yuva varsa havuzun kopya sayısı hiç azalmaz.
- **Denetim**, henüz kimsenin okumadığı hataları bulur ve öbür kopyadan onarır. Kurulum, sistem havuzunu zaten her ay denetler.
- Boş olmayan disk yalnızca `--erase` ile alınır.

## Geri dönüşüm kutusu

Silinen iş yükü birkaç gün bekleyebilir. Kapatılır; diskleri ve numarası durur, projesinin kotasından düşmeye devam eder. Web arayüzünün genel bakış sayfası geri dönüşüm kutusundakileri listeler.

```bash
whiterctl workloads delete 120 --keep-days 7     # 1 ile 90 gün arası
whiterctl bin list
whiterctl bin restore 120                        # olduğu gibi, kapalı olarak geri gelir
whiterctl bin empty 120                          # kalıcı olarak silinir
```

Web arayüzü kendiliğinden yedi gün önerir. `whiterctl`, `--keep-days` verilmezse eskisi gibi hemen siler.

## Başlatma sırası

**Sunucuyla birlikte başlat** açık olan iş yükleri sunucu açılınca başlar: **Başlatma sırası** küçük olan önce başlar ve sunucu her birinden sonra onun **Sonrasında bekle** süresi kadar bekler. Veritabanına sıra 1 ve 30 saniye bekleme, ona ihtiyaç duyan uygulamaya sıra 2 verin.

```bash
whiterctl workloads policy 120 --autostart on --start-order 1 --start-delay 30
```

## İşlemci sınırları

```bash
whiterctl workloads cpu 120 --limit 150          # en çok bir buçuk çekirdek
whiterctl workloads cpu 120 --weight 200         # sunucu yoğunken başkalarının iki katı pay
whiterctl workloads cpu 120 --cores 2,3          # yalnızca sunucunun bu çekirdeklerinde
whiterctl workloads cpu 120 --clear
```

Sınırı operatörler koyabilir. Pay ve çekirdek seçimi başkalarının iş yüklerinden aldığı için yöneticilere aittir.

## Sanal makineye kart ve USB aygıtı

```bash
whiterctl devices                                            # sunucunun kartları ve nasıl paylaşılabildikleri
whiterctl workloads attach 120 --pci 0000:01:00.0            # kartın tamamı
whiterctl workloads attach 120 --pci 0000:01:00.0 --vgpu nvidia-35   # ekran kartının bir parçası
whiterctl workloads attach 120 --usb 046d:c52b               # numaralarıyla bir USB aygıtı
whiterctl workloads detach 120 pci0
```

Web arayüzünde aynısı sanal makinenin **Diğer işlemler > Aygıt bağla** menüsündedir.

## İki ağ kartı tek kart gibi

**Ağ > Sunucunun ağ kartları** veya `whiterctl uplink set eno1 eno2 --mode active_backup` sunucuyu birkaç kart üzerinden bağlar; bir kablo veya bir switch gitse de bağlantı sürer. `active_backup` switch'ten bir şey istemez, `lacp` için switch'in o portları ayarlanmış olmalıdır, `balance` yükü switch'in yardımı olmadan paylaştırır. Değişiklikten sonra sunucunun bağlantısı kalmazsa değişikliği kendisi geri alır.

## Bilinmesi gereken sınırlar

- Bu işlemler şimdiye kadar bir sanal bilgisayarda, içindeki gerçek diskler, ağ kartları, konteynerler ve bir sanal makineyle denendi: sağlık denetimi, yardım dosyası, ayna kurma ve bozma, bozulan diski değiştirme, düzenli denetim, geri dönüşüm kutusu, başlatma sırası, işlemci sınırları ve seçilen çekirdekler, iki kartın tek kart gibi çalışması ve kablosuz bir karta geçişin geri alınması. Bir gerçek bilgisayarda şunlar denendi: sağlık denetimi, yardım dosyası, düzenli denetim, geri dönüşüm kutusu, gerçek bir yeniden başlatmadan sonra başlatma sırası, işlemci sınırları ve seçilen çekirdekler, bir USB aygıtının sanal makineye verilip geri alınması. Gerçek donanımda henüz denenmeyenler: ayna kurma ve disk değiştirme, kurulu bir sunucunun sistem havuzundaki diskler, iki kartın tek kart gibi çalışması (`lacp` buna göre ayarlanmış bir switch ister) ve gerçek bir kartın sanal makineye verilmesi. İhtiyacınız olan verilerin bulunduğu bir havuzun disklerini değiştirmeden önce yedek alın.
- Bu disk işlemleri yalnızca ZFS havuzlarında vardır. Bir dosya sistemindeki düz klasör olan havuzda yoktur.
- Ekran kartını paylaşmak için bunu yapabilen bir kart ve üreticisinin sürücüsü gerekir (lisanslı NVIDIA vGPU, eski işlemcilerde Intel GVT-g). Böyle bir donanım olmadığı için denenemedi. Kartın tamamını vermek için BIOS'ta IOMMU açık olmalıdır.
- Geri dönüşüm kutusu diskleri sakladığı için, oraya silmek günler dolana kadar yer açmaz.
- Başlatmalar arasındaki süre, başlatma istendikten sonra beklenir. Konuk sistemin hazır olup olmadığını bilmez.
- İşlemci sınırı sanal makinelerde, konteynerlerde ve stack'lerde çalışır. Çekirdek seçimi, birkaç iş yükü aynı çekirdeklere bağlanırsa sunucuyu bütün olarak yavaşlatabilir.

```bash
cargo test -p whiter-api --test api_integration host
cargo test -p whiter-host
```
