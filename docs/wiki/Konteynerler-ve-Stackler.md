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

## Stack'ler

![Compose dosyasından stack oluşturma](images/tr/desktop-create-stack.webp)

Bilinen programlar için dosya gerekmez, onlar [uygulama mağazasındadır](Uygulamalar.md).

Stack, bir Compose dosyasını Podman ile çalıştırır.

- Yeni sürüm yüklenirken önce imajlar indirilir; indirme başarısız olursa hiçbir şey değişmez. Sonra yalnızca farklı olan servisler yenilenir. Birimler (volume) korunur.
- Desteklenenler: imaj, komut, ortam değişkenleri, portlar, adlandırılmış birimler, `tmpfs`, ağlar, sağlık denetimi, koşullu bağımlılık, yeniden başlatma kuralı, sınırlar ve dış gizli bilgiler.
- Sunucuya uzanan her şey nedeni yazılarak reddedilir: klasör bağlama, `privileged`, sunucu ad alanları, aygıtlar. `build` de desteklenmez.
- Stack'ler birbirine yalnızca yayımlanan portlardan ulaşabilir. 1024'ün altındaki portlar yayımlanamaz.
- İmajlar yalnızca `--registry` ile izin verilen kaynaklardan gelir. `podman save` veya `docker save` arşivleri de kütüphaneye yüklenebilir.

## Yönetim

- İşlemci ve bellek sınırı çalışırken değişir.
- Günlükler, kullanım ve kabuk uygulamalardan açılır. Kabuk açmak onay ister. Denetim kaydı ne zaman açılıp kapandığını yazar, yazılanları yazmaz.
- **Yalıt** ağı anında keser, süreçler inceleme için çalışmaya devam eder.

## Bilinmesi gereken sınırlar

- `/proc` yerine çekirdeğe soran programlar sunucunun bütün işlemcilerini ve belleğini görür. Sınırlar yine de geçerlidir.
- Servisler yalnızca `whiterd` çalışırken denetlenir ve yeniden başlatılır.
- Podman, stack'in gizli bilgilerini stack'in diskinde okunabilir tutar. Önemliyse diski şifreleyin.
- Stack'in ağlarını değiştirmek bütün konteynerlerini yeniler.
- Havuz dolarsa konteynerler disk hatası alır. Bunun için uyarı kuralı ekleyin.
- Konteynerler henüz kopyalanamaz, başka havuza taşınamaz ve büyütülemez. Klasör türündeki havuzlarda [anlık görüntü](Anlik-Goruntu-ve-Grafikler.md) için kapalı olmaları gerekir.
- Gerçek bir tailnet'e katılma yalnızca Tailscale yerine geçen bir programla denendi.
