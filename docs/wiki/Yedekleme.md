# Yedekleme

[English](Backups.md)

![Yedek depoları, planlar ve geri yükleme noktaları](images/tr/desktop-backup.webp)

Yedek deposu; bir diskteki, ağ paylaşımındaki veya çıkarılabilir diskteki klasördür. Buluttaki bir alan (S3) veya SSH ile girilen başka bir sunucu da olabilir. Yedekler şifrelidir, sıkıştırılmıştır ve yalnızca öncekilerde olmayanı içerir.

1. Masaüstü uygulamasında **Yedekleme** sayfasından depo ekleyin. **Kurtarma anahtarı** yalnızca bir kez gösterilir. Küme kaybolursa o olmadan yedekler okunamaz; bilgisayarın dışında saklayın.
2. `whiterctl backup run 120 vault` hemen yedek alır. Çalışan sanal makineler durmaz. Konteynerler ve stack'ler kapalı olmalıdır.
3. Yedekleme planı bunu her gece kendiliğinden yapar.

- **Hızlı yedek**: Çalışan sanal makinenin yalnızca son yedekten beri değişen yerleri okunur. Hangi durumlarda disk baştan okunur, [aşağıda](#bilinmesi-gereken-sınırlar) yazar.
- **Etikete göre plan**: Plan bütün iş yüklerini, bir projeyi veya bir [etiketi](Konteynerler-ve-Stackler.md#etiketler-ve-notlar) kapsayabilir. Etiketi sonradan alan makine de kendiliğinden plana girer.
- **Hemen devam etme**: `whiterctl backup restore vault shop --vmid 300 --as-copy --instant --start` makineyi doğrudan yedekten açar, disklerini çalışırken kopyalar.
- **Denenmiş yedek**: `whiterctl backup test vault shop` veya plandaki deneme seçeneği yedeği dış bağlantısı olmadan açar, sistemin geldiğini görür ve kopyayı siler.
- **Tek dosya**: `whiterctl backup files` ve `backup get`, hiçbir şey başlatmadan ext2/3/4, FAT ve NTFS içinden dosya alır.
- **Koruma**: Belirlenen gün sayısı dolmadan yedeği yönetici bile silemez.
- **Yanında götürme**: Çıkarılabilir disk plana eklenebilir, `whiterctl backup eject` diski bırakır.
- **Sunucu ayarları**: `whiterctl config-backup host.wrc` ayarları şifreli arşive yazar. Yeni sunucuda `whiterd config restore` ile devam edilir.
- **Ölçme**: `whiterctl benchmark disk local` diski, `whiterctl benchmark network node-2` ağı ölçer.

## Buluta veya başka sunucuya yedek

Her şey sunucudan çıkmadan önce şifrelenir. Sağlayıcı yalnızca anlamsız dosya adlarını, boyutlarını ve ne zaman geldiklerini görür. Masaüstünde **Yedekleme > Depo ekle** penceresinde **S3** veya **SFTP** seçin. Aynısı komutla:

```bash
# Amazon S3, Backblaze B2, Cloudflare R2, Wasabi, Hetzner Object Storage, MinIO, ...
whiterctl backup add bulut --s3 https://s3.eu-central-003.backblazeb2.com --bucket yedeklerim \
  --access-key 003abc --last 7 --weekly 4        # gizli anahtarı sorar

# NAS, Hetzner Storage Box veya SSH açık herhangi bir sunucu
whiterctl backup add kutu --sftp u123@u123.your-storagebox.de:whiter --port 23 --key-file ~/.ssh/yedek
```

- SFTP'de önce sunucunun anahtarı gösterilir; sağlayıcının yazdığıyla karşılaştırın. Anahtar saklanır, başka anahtarla gelen sunucu reddedilir.
- En iyisi evde bir depo tutup plandaki kopyalama seçeneğiyle yedekleri buluta da göndermektir: `"repository": "vault", "copy_to": "bulut"`. Geri yükleme evden hızlı olur, yangında ikisi birden gitmez.
- Giriş bilgileri kümenin kasasında saklanır. Sağlayıcıda yalnızca bu alana erişebilen ayrı bir anahtar oluşturun.
- Alan eski sürümleri saklıyorsa (B2 bunu kendiliğinden yapar) yaşam döngüsü kuralını "yalnızca son sürümü sakla" yapın. Yoksa silinen yedekler de ücretlendirilir. Object Lock da çalışır: Silinen dosya, kilit süresi dolunca gerçekten yok olur.
- Uzaktaki depodan makineyi hemen açmak mümkündür ama her blok internet bağlantınızdan gelir. Büyük makineleri normal geri yükleyin.
- Felaketten sonra yeni küme, `whiterctl backup add` ve `--recovery-key-file` ile depoyu yeniden açar.

## Her şey ne kadar korunuyor?

Web arayüzünde **Yedekleme > Koruma (3-2-1)** veya `whiterctl backup protection`, her iş yükünü eski kurala göre ölçer: üç kopya, iki ayrı depolama, biri başka yerde. Kümeye 100 üzerinden puan verir. Yalnızca düzenli olan şeyler sayılır: yedekleme planları ve [başka yerdeki kopyalar](Kume.md#başka-yerdeki-kopyalar). Birinin bir kez elle aldığı yedek gelecek ay hiçbir şeyi korumaz.

| Düzey | Anlamı |
| --- | --- |
| Yok | Hiç yedek yok |
| Zayıf | Yedekler yalnızca iş yükünün kendi sunucusunda veya en yenisi eski |
| Orta | Sunucunun dışında yedek var ama tek yerde, uzakta yok veya son yedekleme başarısız |
| İyi | İki ayrı yer, biri başka yerde ve son yedekleme başarılı |

Ayrıca hiçbir yedek silinmeye karşı kilitli değilse ve hiçbiri [denenmemişse](#yedekleme) bunu da söyler.

**Olağan dışı yedek**: Diskin büyük kısmı önceki yedekten beri değişmişse ve değişenlerin neredeyse tamamı rastgele veri gibi görünüyorsa yedek işaretlenir ve [bildirim](Bildirimler.md) gönderilir. Fidye yazılımı dosyaları şifreledikten sonra disk böyle görünür. Ne olduğu anlaşılana kadar eski yedekleri saklayın. Diski bilerek şifrelemek veya sıkıştırılmış dosyalarla doldurmak da aynı görünür.

Dizüstü ve masaüstü bilgisayarların dosyaları için ayrı sayfa var: [Bilgisayarlarınızın yedeği](Bilgisayar-Yedekleri.md).

## Bilinmesi gereken sınırlar

- Yedek deposunda her zaman yalnızca yeni bloklar saklanır. Yalnızca değişen yerlerin **okunması** ise çalışan sanal makineler içindir. Makine yeniden başladıktan, başka sunucuya veya havuza taşındıktan, bir yedek yarıda kaldıktan sonra ve en geç 30 günde bir disk baştan sona okunur. Kapalı makinelerde, konteynerlerde, stack'lerde ve başka kümeye kopyalamada her seferinde böyledir.
- XFS, Btrfs, ZFS ve şifreli birimlerden tek dosya alınamaz; yedeğin tamamı geri yüklenir.
- Deneme yalnızca sanal makineleri açar. Konteyner ve stack yedeklerinde her şeyin okunabildiğine bakılır.
- Koruma süresi, sunucuda root olan birini durduramaz. Bunun için değiştirilemez depo, silmeye izin vermeyen paylaşım veya çekmecedeki bir disk gerekir.
- Sunucu ayarları arşivi kasa parolasını içermez. Onu ayrıca saklayın.
