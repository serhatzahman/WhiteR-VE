# Anlık görüntüler ve grafikler

[English](Snapshots-and-Graphs.md)

## Anlık görüntüler

![Bir sanal makinenin anlık görüntüleri](images/tr/desktop-snapshots.webp)

Anlık görüntü; sanal makinenin, konteynerin veya stack'in disklerini o anki hâliyle birkaç saniyede saklar. Güncellemeden veya denemeden önce alın, bir şey bozulursa o ana dönün.

```bash
whiterctl snapshots take 120 guncelleme-oncesi --description "Sürüm 5'ten önce"
whiterctl snapshots list 120
whiterctl workloads stop 120
whiterctl snapshots restore 120 guncelleme-oncesi
whiterctl snapshots delete 120 guncelleme-oncesi
```

Masaüstü uygulamasında iş yükünün **Anlık görüntüler** sekmesinde, Android uygulamasında iş yükünün sayfasındadır.

- **Anlık görüntü yedek değildir.** İş yüküyle aynı disklerdedir ve disk bozulursa onunla birlikte kaybolur. [Yedekler](Yedekleme.md) başka yerde durur.
- Bir ana dönmek, o andan sonra yazılan her şeyi siler. Bu yüzden önce sorulur ve silme gibi onay gerekir. İş yükü kapalı olmalıdır. Dönüş yarıda kesilirse, yeniden yapılana kadar iş yükü başlatılmaz.
- Çalışırken alınan görüntü, elektrik kesintisinden sonraki hâl gibidir; günümüz dosya sistemleri bundan sorunsuz açılır. QEMU konuk aracısı kuruluysa dosya sistemleri önce diske yazılır. Kapalıyken alınan her durumda eksiksizdir. Listede hangisi olduğu yazar.
- İş yükü başına en çok 32 tane olabilir. Başta az yer tutar, sonra değişen veri kadar büyür.

| Havuz | Çalışırken | Geri dönüş |
| --- | --- | --- |
| ZFS | hepsi | yalnızca en yenisine. Önce daha yenilerini silin |
| LVM-Thin, Ceph RBD | hepsi | istediğinize |
| Klasör (`qcow2`) | sanal makineler. Konteyner ve stack kapalı olmalı | istediğinize |

### Bilinmesi gereken sınırlar

- Yalnızca diskler saklanır; bellek, donanım, ağ kartları ve bellenim ayarları saklanmaz. Stack'lerde o zamanki Compose dosyası da geri gelir.
- Anlık görüntüsü olan disk başka havuza taşınamaz. İş yükü de yalnızca iki sunucunun ortak depolaması varsa başka sunucuya taşınır. Şifreli diskli iş yüklerinin görüntüsünden kopya çıkarılamaz.

## Grafikler

![Bir sanal makinenin bir günde kullandıkları](images/tr/desktop-graphs.webp)

Her sunucu dakikada bir kendisinin ve iş yüklerinin kullanımını kaydeder: işlemci, bellek, disk, ağ ve ölçülebiliyorsa sunucunun gücü. Uygulamalarda **Ölçümler** başlığı altında, iş yükünün sayfasında ve genel bakışta görünür. İş yükünün CPU değeri bütün işlemcilerinin payıdır. Fareyle üstüne gelin veya dokunun, o anın değerleri yazar.

```bash
whiterctl history 120 --range week       # hour, day, week, month, year
whiterctl history --node node-1
```

| Aralık | Her değer |
| --- | --- |
| Saat | 1 dakika |
| Gün | 5 dakika |
| Hafta | yarım saat |
| Ay | 2 saat |
| Yıl | 1 gün |

Değerler ortalamadır; işlemcinin en yüksek değeri de gösterilir. Kayıtlar her sunucunun veri klasöründeki `history.redb` dosyasındadır, küçük kalır ve bir yıl sonra silinir. İş yükü birden çok sunucuda çalıştıysa parçalar birleştirilir.

### Bilinmesi gereken sınırlar

- Uygulamalar iş yükünün işlemci kullanımını bütün işlemcilerinin payı olarak gösterir. `whiterctl`, API ve uyarı kuralları bir işlemciyi %100 sayar; orada dört işlemcili makine %400'e ulaşabilir.
- Ceph'teki sanal makine disklerinin ve `user` kipindeki ağ kartlarının trafiği sayılmaz.
- Kayıtlar yedeklere girmez, sunucu giderse onlar da gider. Daha fazlası için Prometheus'a uygun `/metrics` vardır.
