# Yedekleme

[English](Backups.md)

![Yedek depoları, planlar ve geri yükleme noktaları](images/tr/desktop-backup.webp)

Yedek deposu; bir diskteki, ağ paylaşımındaki veya çıkarılabilir diskteki klasördür. Yedekler şifrelidir, sıkıştırılmıştır ve yalnızca öncekilerde olmayanı içerir.

1. Masaüstü uygulamasında **Yedekleme** sayfasından depo ekleyin. **Kurtarma anahtarı** yalnızca bir kez gösterilir. Küme kaybolursa o olmadan yedekler okunamaz; bilgisayarın dışında saklayın.
2. `whiterctl backup run 120 vault` hemen yedek alır. Çalışan sanal makineler durmaz. Konteynerler ve stack'ler kapalı olmalıdır.
3. Yedekleme planı bunu her gece kendiliğinden yapar.

- **Hemen devam etme**: `whiterctl backup restore vault shop --vmid 300 --as-copy --instant --start` makineyi doğrudan yedekten açar, disklerini çalışırken kopyalar.
- **Denenmiş yedek**: `whiterctl backup test vault shop` veya plandaki deneme seçeneği yedeği dış bağlantısı olmadan açar, sistemin geldiğini görür ve kopyayı siler.
- **Tek dosya**: `whiterctl backup files` ve `backup get`, hiçbir şey başlatmadan ext2/3/4, FAT ve NTFS içinden dosya alır.
- **Koruma**: Belirlenen gün sayısı dolmadan yedeği yönetici bile silemez.
- **Yanında götürme**: Çıkarılabilir disk plana eklenebilir, `whiterctl backup eject` diski bırakır.
- **Sunucu ayarları**: `whiterctl config-backup host.wrc` ayarları şifreli arşive yazar. Yeni sunucuda `whiterd config restore` ile devam edilir.
- **Ölçme**: `whiterctl benchmark disk local` diski, `whiterctl benchmark network node-2` ağı ölçer.

## Bilinmesi gereken sınırlar

- Yalnızca yeni bloklar saklansa da her yedekte diskin tamamı okunur.
- XFS, Btrfs, ZFS ve şifreli birimlerden tek dosya alınamaz; yedeğin tamamı geri yüklenir.
- Deneme yalnızca sanal makineleri açar. Konteyner ve stack yedeklerinde her şeyin okunabildiğine bakılır.
- Koruma süresi, sunucuda root olan birini durduramaz. Bunun için değiştirilemez depo, silmeye izin vermeyen paylaşım veya çekmecedeki bir disk gerekir.
- Sunucu ayarları arşivi kasa parolasını içermez. Onu ayrıca saklayın.
