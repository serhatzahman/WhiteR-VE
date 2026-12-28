# Elektrik kesintisi

[English](Power-Failures.md)

Kesintisiz güç kaynağı (UPS) bağlıysa sunucu elektriğin kesildiğini fark eder ve akü bitmeden her şeyi düzgünce kapatır. Bu ayar olmadan UPS, sunucunun işin ortasında kapanmasını yalnızca geciktirir.

## Kurulum

UPS'in veri kablosunu (USB) sunucuya takın. Sonra masaüstü uygulamasında **Ayarlar > Sunucular**, web arayüzünde **Ayarlar > Sunucu**, telefonda **Menü > Sunucular** sayfasını açın. Komut satırıyla:

```bash
whiterctl ups set --min-charge 30                # APC, Eaton ve CyberPower aygıtlarının çoğu
whiterctl ups set --driver nutdrv_qx             # daha ucuz aygıtların çoğu
whiterctl ups show
```

Birden çok sunucu aynı UPS'e bağlıysa kabloyu birine veya bir NAS'a takın. Diğerleri ağ üzerinden sorar:

```bash
whiterctl ups set --host 192.168.1.5 --ups-name ups --node node-2
```

Synology ve QNAP cihazları, UPS ayarlarından izin verilirse bu soruları yanıtlayabilir.

## Ne olur

1. Elektrik kesilir ve [bildirim](Bildirimler.md) gelir.
2. Akü seçtiğiniz düzeyin altına inince, seçtiğiniz dakika dolunca veya UPS akünün bitmek üzere olduğunu bildirince sunucu önce bütün iş yüklerini, sonra kendisini düzgünce kapatır.
3. Elektrik daha önce gelirse her şey olduğu gibi sürer.

**Ardından prizleri kapat** (`--cut-outlets`) seçiliyse UPS en sonda kendini kapatır. Elektrik gelince prizlerini yeniden açar; BIOS ayarı elektrik gelince açılacak şekildeyse sunucu da kendiliğinden başlar. UPS'e bağlı diğer aygıtlar da kapanır.

Bir kez deneyin: sunucunun değil UPS'in fişini çekin ve `whiterctl ups show` çıktısını izleyin.

## Sunucuda gerekenler

0.6.0 ve sonraki ISO'larla kurulan sunucularda sürücüler hazırdır. Diğerlerinde: `apt install nut-server`. Sürücüyü WhiteR VE kendisi başlatır, Network UPS Tools için ayrıca ayar yapmanız gerekmez.

## Bilinmesi gereken sınırlar

- Kapanış için yeterli akü payı bırakın. Büyük sanal makinelerin kapanması dakikalar sürer.
- Modem ve switch de UPS'e bağlı olmalıdır, yoksa bildirim evden çıkamaz ve diğer sunucular soru soramaz.
- UPS veya karşıdaki bilgisayar yanıt vermez olursa sunucu yalnızca elektrik zaten kesilmişse kapanır.
- Bu özellik Network UPS Tools'un taklit aygıtıyla denendi, henüz gerçek bir UPS ile denenmedi.
