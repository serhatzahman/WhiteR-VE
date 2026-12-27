# Ağlar, güvenlik duvarı ve ters proxy

[English](Networks.md)

Linux'ta `whiterd` ağları kendisi yönetir. Bunun için root yetkisi ile `ip`, `bridge`, `tc` ve `nft` gerekir; tüneller için `wg`, tailnet için kurulu Tailscale gerekir.

## Ağlar

![Kümenin ağları](images/tr/desktop-network.webp)

- Bir ağ tek projeye ayrılabilir veya bütün projelere açık olabilir.
- NAT açılırsa makineler internete sunucunun adresiyle çıkar. Ağlar sunucu üzerinden birbirine ulaşamaz.
- Dışarıya bağlantı üç türlüdür: fiziksel ağ kartı, VLAN veya birden çok sunucuyu aynı ağda birleştiren VXLAN.
- Bir makine kullandığı sürece ağ silinemez.

### Otomatik adres ve adlar

Ağ penceresindeki **Otomatik adres (DHCP ve DNS)** açılınca sunucu, o ağdaki iş yüklerine kendiliğinden adres verir ve birbirlerini adlarıyla bulmalarını sağlar.

- Ağda sunucunun bir IPv4 adresi olmalıdır. İlk ve son adres boş bırakılırsa ağın tamamı kullanılır.
- Her ağ kartı var olduğu sürece aynı adresi alır; yeniden başlatma ve başka sunucuya taşıma bunu değiştirmez. Adresler ağ listesinde ve `whiterctl networks --addresses` çıktısında görünür.
- İş yükleri birbirini adıyla bulur: `shop` veya `shop.internal`. Diğer adlar, ağda NAT açıksa sunucunun ad sunucularına sorulur. NAT kapalıysa dışarıya yol verilmez ve dış adlar yanıtlanmaz.

## Güvenlik duvarı ve canlı trafik

![Kabul edilen ve engellenen bağlantılar](images/tr/desktop-network-traffic.webp)

- Kurallar makineye, konteynere veya stack'e verilir. Oluştururken verilirse ilk açılıştan önce geçerli olur.
- Bütün kurallar tek adımda değişir; kuralsız kalınan bir an olmaz.
- Canlı trafik engellenen bağlantıları, istenirse kabul edilenleri de gösterir. Kullanıcılar yalnızca kendi projelerini görür.
- Yöneticiler hızı sınırlayabilir ve trafiği inceleme için başka bir makineye kopyalayabilir.

## Tüneller ve tailnet

![WireGuard ve Tailscale](images/tr/desktop-network-private.webp)

- WireGuard anahtarı sunucuda üretilir ve hiç gösterilmez. Karşı taraf için yalnızca açık anahtar verilir.
- Tailscale için bir giriş anahtarı yeterlidir ve saklanmaz. `login_server` ile Headscale seçilir.

## Ters proxy

![Yayımlanan servisler](images/tr/desktop-network-routes.webp)

```bash
whiterd --proxy-http 0.0.0.0:80 --proxy-https 0.0.0.0:443 --acme --acme-contact admin@example.com
```

Bir makine alan adıyla dışarıya açılabilir. Sertifika Let's Encrypt'ten alınır ve kendiliğinden yenilenir. Alan adı bu sunucuya yönlenmeli ve 80 numaralı port internetten açık olmalıdır. Servis yalnızca tailnet'e de açılabilir.

## Bilinmesi gereken sınırlar

- Zaten DHCP dağıtan bir modem veya yönlendirici olan ağda (örneğin ev ağınıza bağlı köprüde) otomatik adresi kapalı bırakın; ikisi birbirine karışır.
- Konuğun içinde elle veya cloud-init ile verilen adresleri `whiterd` bilmez. Aralığı bunların dışında seçin.
- Yalnızca IPv4 adresi dağıtılır. Aralık değişirse iş yükleri yeni adresi yeniden başlayınca veya bir gün içinde alır.
- Sıkılaştırılan kurallar açık bağlantıları kesmez. Yalnızca **Yalıt** keser.
- Güvenlik duvarı sunucunun kendisi ve ters proxy için de geçerlidir. Sunucunun o ağdaki adresine izin verin.
- `user` kipindeki ağ kartlarında güvenlik duvarı kullanılamaz; köprü kullanın.
- Tünel dışındaki VXLAN şifreli değildir.
- NAT, sunucunun tamamında IP yönlendirmeyi açar.
- Tailnet'ten ayrılmak veya bağlı olduğunuz ağ kartını değiştirmek sizi dışarıda bırakabilir.
