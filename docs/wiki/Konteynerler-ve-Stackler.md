# Konteynerler ve Compose stack'leri

[English](Containers-and-Stacks.md)

İkisi için de `whiterd`, cgroups v2 kullanan bir sunucuda root olarak çalışmalıdır. Eksik bir şey varsa program yine açılır, eksiği günlüğüne yazar ve yalnızca o türü reddeder. `--hypervisor containers`, sanal makine çalıştıramayan sunucular içindir.

Her konteynerin ve stack'in kendi diski, kendi yetkisiz kullanıcı aralığı, kendi işlemci ve bellek sınırı vardır. Hiçbiri sunucunun kullanıcı kimlikleriyle çalışmaz. İstenirse disk şifrelenir.

## Sistem konteynerleri

![Sistem konteyneri oluşturma](images/tr/desktop-create-ct.webp)

- Katalogda Debian, Ubuntu ve Alpine şablonları vardır. İçinde `/sbin/init` olan başka tam sistemler de çalışır.
- Adres verilmezse konteyner DHCP sunucusuna sorar.
- Kasadaki bir Tailscale anahtarı seçilirse konteyner ilk açılışta tailnet'e katılır.
- `nesting` kendiliğinden açıktır. `tun`, VPN programları için `/dev/net/tun` sağlar.

### Sunucunun USB aygıtları

Sistem konteyneri, sunucusuna takılı USB aygıtlarını kullanabilir; örneğin akıllı ev için bir Zigbee çubuğu ya da bir yazıcı. Konteyneri durdurun ve menüsünden **Sunucunun USB aygıtları** seçin ya da `{"devices": [{"vendor_id": 4292, "product_id": 60000}]}` ile `PUT /workloads/{vmid}/usb-devices` gönderin. Sunucuda `lsusb` iki numarayı da onaltılık gösterir, API ise onluk ister: 4292 ve 60000, `10c4:ea60` demektir.

- Konteyner aygıt dosyalarını alır (`/dev/ttyUSB0`, `/dev/ttyACM0`, `/dev/hidraw0`, `/dev/bus/usb/...`, kameralar, yazıcılar). USB diskler verilmez.
- Aygıt konteyner başlarken takılı olmalıdır; çıkarılıp yeniden takılan aygıt için konteyner yeniden başlatılır.
- Aygıtı yalnızca yöneticiler verebilir, konteyner başına en çok dört tane; böyle bir konteyner başka sunucuya taşınamaz.

## Stack'ler

![Compose dosyasından stack oluşturma](images/tr/desktop-create-stack.webp)

Bilinen programlar için dosya gerekmez, onlar [uygulama mağazasındadır](Uygulamalar.md).

Stack, bir Compose dosyasını Podman ile çalıştırır.

- Yeni sürüm yüklenirken önce imajlar indirilir; indirme başarısız olursa hiçbir şey değişmez. Sonra yalnızca farklı olan servisler yenilenir. Birimler (volume) korunur.
- Desteklenenler: imaj, komut, ortam değişkenleri, portlar, adlandırılmış birimler, `tmpfs`, ağlar, sağlık denetimi, koşullu bağımlılık, yeniden başlatma kuralı, sınırlar ve dış gizli bilgiler.
- [Paylaşılan klasörler](Paylasilan-Klasorler.md#uygulamalarda) dış birim olarak kullanılır.
- Sunucuya uzanan her şey nedeni yazılarak reddedilir: klasör bağlama, `privileged`, sunucu ad alanları, aygıtlar. `build` de desteklenmez.
- Stack'ler birbirine yalnızca yayımlanan portlardan ulaşabilir. 1024'ün altındaki portlar yayımlanamaz; yalnızca `--stack-service-port` ile izin verilenler açılır (varsayılan: DNS için 53 ve 853).
- İmajlar yalnızca `--registry` ile izin verilen kaynaklardan gelir. `podman save` veya `docker save` arşivleri de kütüphaneye yüklenebilir.

## Yönetim

- İşlemci ve bellek sınırı çalışırken değişir.
- **Diski büyüt** veya `whiterctl workloads grow 300 --size 80`, konteyner ya da stack kapalıyken diskini büyütür. Alan bir sonraki açılışta kullanılır.
- **Kopyala**, kapalı bir konteyneri ya da stack'i kopyalar; bir [anlık görüntüsünü](Anlik-Goruntu-ve-Grafikler.md) çalışırken de kopyalayabilir: `whiterctl workloads clone 300 310 shop-deneme`. [Mağazadaki](Uygulamalar.md) uygulamalar boş port alır. Diğer stack'lerde portları gösterilen Compose dosyasında değiştirin.
- Günlükler, kullanım ve kabuk uygulamalardan açılır. Kabuk açmak onay ister. Denetim kaydı ne zaman açılıp kapandığını yazar, yazılanları yazmaz.
- **Yalıt** ağı anında keser, süreçler inceleme için çalışmaya devam eder.

## Etiketler ve notlar

Her iş yükü, sanal makineler de, `ev`, `iş` veya `test` gibi etiketler ve serbest bir not taşıyabilir. Etiketler listeyi süzer, [yedek planlarında](Yedekleme.md) kullanılır ve birkaç iş yüküne birden iş yaptırır:

```bash
whiterctl workloads label 120 --add ev --notes "Ailenin fotoğrafları"
whiterctl workloads list --tag ev
whiterctl workloads stop --tag ev
```

En çok 16 etiket olabilir. Notlar şifrelenmez, projeyi görebilen herkes okur; parolaları kasada saklayın.

## Bilinmesi gereken sınırlar

- `/proc` yerine çekirdeğe soran programlar sunucunun bütün işlemcilerini ve belleğini görür. Sınırlar yine de geçerlidir.
- Servisler yalnızca `whiterd` çalışırken denetlenir ve yeniden başlatılır.
- Podman, stack'in gizli bilgilerini stack'in diskinde okunabilir tutar. Önemliyse diski şifreleyin.
- Stack'in ağlarını değiştirmek bütün konteynerlerini yeniler.
- Havuz dolarsa konteynerler disk hatası alır. Bunun için uyarı kuralı ekleyin.
- Konteynerler henüz başka havuza taşınamaz. Klasör türündeki havuzlarda [anlık görüntü](Anlik-Goruntu-ve-Grafikler.md) için kapalı olmaları gerekir.
- Diskler sonradan küçültülemez. Şifreli diskler kopyalanamaz.
- Stack kopyası imajlarını yeniden indirir ve aslıyla aynı paylaşılan klasörleri okur.
- [Paylaşılan klasör](Paylasilan-Klasorler.md) kullanan stack başka sunucuya taşınamaz.
- Gerçek bir tailnet'e katılma yalnızca Tailscale yerine geçen bir programla denendi.
