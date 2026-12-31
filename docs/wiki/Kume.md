# Küme, enerji, güncelleme ve uzak kopyalar

[English](Cluster.md)

![Sunucular, iş yükleri ve ağlar](images/tr/desktop-topology.webp)

Önce her sunucuda `whiterd` programını [servis olarak](Baslangic.md#servis-olarak-kurma) kurun.

## Küme kurma

Bütün sunucularda aynı `WHITER_VAULT_PASSPHRASE`, eşit saatler ve birbirine açık 8444 portu gerekir. Bu komutlardan önce servisi durdurun, sonra başlatın:

```bash
# İlk sunucuda; iş yükleri korunur
whiterd cluster init --address 10.0.0.1:8444
# Öbürlerinde; henüz iş yükü olmamalı
whiterd cluster join --address 10.0.0.2:8444 --token-file /root/davet
```

Daveti, kümedeki bir sunucuda `whiterctl api POST cluster/invitations` oluşturur.

- Her sunucu API'nin tamamına yanıt verir.
- Değişiklikler çoğunluk ister. Üç sunucu bir, beş sunucu iki arızaya dayanır. İki sunuculu kümede biri olmadan öbürü değişiklik yapamaz.
- Çoğunluk kalıcı olarak kaybolursa `whiterd cluster recover --others-are-gone` tek sunucuyla devam eder. Öbürleri eski verileriyle bir daha açılmamalıdır.

### İki sunucu ve bir tanık

İki sunuculu kümede biri yokken diğeri hiçbir şeyi değiştiremez. Hiçbir şey çalıştırmayan üçüncü bir makine bunu çözer: **tanık** yalnızca çoğunluk için sayılır, böylece iki sunucudan biri devre dışı kalabilir. Debian 13 kurulu küçük bir x86_64 bilgisayar ya da sanal makine yeter; yeter ki o iki sunucudan birinin üstünde çalışmasın.

```bash
apt install --no-install-recommends ./whiter-ve_0.10.0_amd64.deb
echo WHITER_HYPERVISOR=witness >> /etc/whiter/whiterd.env      # ve diğerleriyle aynı WHITER_VAULT_PASSPHRASE
whiterd cluster join --address 10.0.0.3:8444 --token-file /root/invitation
systemctl enable --now whiterd
```

Tanığa iş yükü verilmez, taşıma ya da dengeleme hedefi olmaz, sağlık denetimi ondan sanallaştırma istemez. Sunucu listesinde tanık olarak işaretlenir. ARM bilgisayarlar için henüz paket yok.

## Taşıma

![Bir makineyi başka sunucuya taşıma](images/tr/desktop-migrate.webp)

- Sanal makineler taşınırken çalışmaya devam eder. Topoloji ekranında makineyi başka sunucuya sürüklemek yeterlidir.
- Ortak havuzdaki (`shared:` veya `rbd`) diskler kopyalanmaz.
- Konteynerler ve stack'ler taşınırken yeniden başlar.
- Aktarılmış aygıtı olan, duraklatılmış veya yalıtılmış makineler çalışırken taşınamaz.

## Yüksek erişilebilirlik ve bakım

- Bir sunucu bozulursa yüksek erişilebilir makineler, öncelik sırasıyla öbür sunucularda açılır. Diskleri ortak havuzda olmalıdır.
- Kümeyle bağlantısı kopan sunucu bu makineleri kendisi durdurur. Takılan sunucuyu `--watchdog /dev/watchdog` veya yönetim denetleyicisi kapatır. İkisi de yoksa bir insanın sunucunun kapalı olduğunu onaylaması gerekir. Yanlış onay diskleri bozar.
- `whiterctl maintenance SUNUCU on` sunucuyu boşaltır, `off` taşınan her şeyi geri getirir.

## Dengeleme ve enerji

- Yük dengeleme kapalı, öneri veren veya kendiliğinden çalışan kipte olabilir. Makineler bir arada veya ayrı tutulabilir.
- Enerji tasarrufu gereksiz sunucuları boşaltıp kapatır, gerekince uyandırır. Bunun için IPMI, Redfish veya Wake-on-LAN gerekir.
- Tüketim kWh ve verilen fiyatla para olarak gösterilir. Güç ölçemeyen sunucular sayılmaz.

## Gruplar ve takvim

![Takvim](images/tr/desktop-schedules.webp)

Birlikte çalışan makineler, belirlenen sırayla açılıp ters sırayla kapanan bir grup olabilir. Takvim; açma, kapatma, bakım ve enerji tasarrufunu belirli saatlerde yapar.

## Sunucu güncellemeleri

ZFS ve `systemd-boot` kullanan sunucularda güncelleme, sistemin bir kopyasına kurulur ve bir kez denenir. Her şey çalışıyorsa kalıcı olur, çalışmıyorsa sunucu on dakika sonra eski sisteme döner. Sunucu profilleri, sunucuların nasıl ayarlanması gerektiğini saklar ve farkları gösterir.

## Bütün sunucuları güncelleme

Web arayüzünde **Ayarlar > Sunucu > Tüm sunucuları güncelle** veya `whiterctl update-all start`, yeni sürümü sunuculara birer birer kurar. Sıradaki sunucu, önceki yeni sürümle yeniden çalışmaya başladıktan sonra başlar; küme adına karar veren sunucu en sona kalır. Sunucu güncellenirken iş yükleri çalışmaya devam eder. **Önce konukları başka sunucuya taşı** seçilirse her sunucu önce bakıma alınıp boşaltılır; bu daha yavaştır ve öbür sunucularda yer gerektirir.

```bash
whiterctl update-all status            # hangi sunucuda hangi sürüm var, güncelleme nerede
whiterctl update-all start --no-empty  # en yeni sürüm, iş yükleri taşınmadan
whiterctl update-all stop              # sıradaki sunucuya geçme
```

Bir sunucu güncellenemezse öbürlerine dokunulmaz; plan, bir yönetici yeniden başlatana veya kaldırana kadar bekler.

## Başka yerdeki kopyalar

Bir sunucu veya küme, aynı kümede olmayan başka bir yere düzenli kopya gönderebilir.

1. Alan taraf `--replica-dir /srv/replicas` ile çalışır ve bir anahtar oluşturur.
2. Gönderen taraf adresi, anahtarı ve sertifika parmak izini kaydeder.
3. Her makine için ne sıklıkta gönderileceği ve kaç kopya tutulacağı seçilir.
4. İlk yer kaybolursa kopya, alan tarafta durdurulmuş bir makineye dönüştürülür.

Yalnızca yeni bloklar gönderilir ve alan tarafta şifrelenir. `protect_days`, gönderen taraf ele geçirilse bile kopyaların silinmesini engeller. API çağrıları [İngilizce sayfada](Cluster.md#copies-at-another-site) yazılıdır.

Web arayüzünde bunların hepsi yöneticiler için vardır: **Yedekleme > Diğer yerleşkeler** kopyaların gönderileceği yeri saklar, **Yedekleme > Buraya gönderen kümeler** başka bir kümeye izin verir ve anahtarını bir kez gösterir, gelen kopyalar altında **İş yüküne dönüştür** ile listelenir, iş yükünün menüsünde **Başka yerleşkeye kopyala** bulunur.

## Felaket planları

Kopya alan sunucuda plan şunu söyler: Öbür yer kaybolursa hangi kopyalar iş yüküne dönüşecek, hangi sırayla başlayacak ve her birinden sonra ne kadar beklenecek. Web arayüzünde **Yedekleme > Felaket planları** altındadır.

```bash
whiterctl recovery copies                                      # buradaki kopyalar
whiterctl recovery add ofis --copy db=60 --copy web --copy mail
whiterctl recovery try ofis                                    # istediğiniz zaman deneyin
whiterctl recovery clean-up ofis                               # denemenin oluşturduklarını sil
whiterctl recovery run ofis                                    # gerçek kurtarma
```

Deneme, kendi adı ve kimliği olan kopyalar oluşturur ve bunlar kimseye ulaşamaz: Sanal makinelerin ağ kartları hiçbir yere bağlı değildir, konteynerlerin ağ kartı yoktur, stack'ler kapalı kalır. `--test-bridge` verilirse denemenin iş yükleri yalnızca o köprü üzerinden birbirine ulaşır; köprünün dışarıya çıkışı olmamalıdır.

## Bilinmesi gereken sınırlar

- Denetim kaydını her sunucu kendisi tutar. Kümeden kopan sunucu, o sırada iptal edilen bir anahtarı bir süre daha kabul edebilir.
- Ters proxy adresleri, makinenin çalıştığı sunucuya yönlenmelidir.
- Taşınan diskler için hedefte diskin tam boyutu kadar boş yer gerekir.
- Uzak kopya her seferinde diskin tamamını okur ve sıkıştırmaz. Konteynerler ve stack'ler kopya sırasında kapalı olmalıdır.
- Kopyayı devreye almak eski makineyi durdurmaz.
