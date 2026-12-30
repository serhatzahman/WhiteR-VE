# Komut satırı, açıklamalar, Terraform ve yapay zekâ

[English](Automation.md)

## `whiterctl`

```bash
whiterctl login ev --endpoint https://node-1:8443 -u admin
whiterctl status
whiterctl vm list
whiterctl vm stop 120
whiterctl snapshots take 120         # list, restore ve delete de var
whiterctl history 120 --range week  # ne kadar kaynak kullandığı
whiterctl networks --addresses      # hangi adresin kimde olduğu
whiterctl approvals list            # başkalarının onay bekleyen istekleri
whiterctl approvals approve 3f2a    # kimliğin başı yeterli
whiterctl apps install jellyfin --project web --pool tank   # uygulama mağazasından
whiterctl notices --follow          # sorunlar, oldukça
whiterctl workloads grow 120 --disk disk0 --size 80         # diski büyütme
whiterctl workloads clone 120 125 deneme --snapshot temiz   # eski bir halinin kopyası
whiterctl shares list               # save, set-account da var: ağ sürücüleri
whiterctl users list                # add, set, reset de var
whiterctl ups show                  # sunucunun aküsü
whiterctl update --install          # yeni sürüm
whiterctl workloads stop --tag test # etiketi taşıyan her şey
whiterctl storage                   # havuzlar ve ne zaman dolacakları
whiterctl apps updates              # hangi uygulamaların yeni sürümü var
whiterctl checkup                   # sunucuda neyin yanlış olduğu, en önemlisi başta
whiterctl support-bundle s.tar.gz    # yardım edecek kişiye gereken bilgiler, parolasız
whiterctl pools show rpool          # mirror, detach, replace, check, monthly de var: havuzun diskleri
whiterctl bin list                  # restore, empty de var: geri getirilebilen silinmiş iş yükleri
whiterctl workloads delete 120 --keep-days 7                # geri dönüşüm kutusuna
whiterctl workloads policy 120 --autostart on --start-order 1 --start-delay 60   # sunucudan sonra ne zaman başlayacağı
whiterctl workloads cpu 120 --limit 150 --weight 200 --cores 0,1    # ne kadar işlemci alacağı
whiterctl devices                   # sanal makineye verilebilen kartlar ve paylaşılan ekran kartları
whiterctl workloads attach 120 --usb 046d:c52b              # --pci ve detach de var
whiterctl uplink                    # set de var: sunucunun ağ kartları, birleşik olarak da
whiterctl backup protection         # her iş yükünün 3-2-1 puanı
whiterctl pc backup ~/Belgeler      # list, files, restore de var: bu bilgisayarın dosyaları
whiterctl syslog set kayit.example.org --protocol tcp       # show, test, remove de var
whiterctl directory set ldaps://dc.example.org --base-dn dc=example,dc=org --role operator
whiterctl update-all start          # status, stop da var: sunucular sırayla
whiterctl recovery list             # copies, add, try, run, clean-up da var: felaket planları
whiterctl api GET cluster/energy    # kendi komutu olmayan her şey
```

Yeni komutlar [Sunucu bakımı](Sunucu-Bakimi.md) ve [Bilgisayarlarınızın yedeği](Bilgisayar-Yedekleri.md) sayfalarında örnekleriyle anlatılır.

Birden çok adres verilirse ilk yanıt veren kullanılır. `whiterctl login ev --browser` [başka bir hesapla](Kullanicilar.md) giriş yapar. `-o json` programlar içindir. Betikler, `whiterctl tokens create` ile alınan anahtarı `WHITER_TOKEN` değişkeninde kullanır.

## Açıklama dosyaları: `whiterctl apply`

```yaml
project: web
workloads:
  - vmid: 120
    name: shop
    kind: lxc_ct
    vcpus: 2
    memory_mib: 1024
    container:
      template: debian-12.tar.zst
      disk: { size_gib: 8, pool: tank }
      nics: [{ bridge: vmbr0 }]
  - { vmid: 119, state: absent }
```

`whiterctl plan -f kume.yaml` neyin değişeceğini gösterir, `whiterctl apply` uygular, `whiterctl export` var olanı yazar. Dosyada olmayan hiçbir şey silinmez. Veri kaybettirecek değişiklikler `--allow-data-loss` ister.

## Terraform ve OpenTofu

`terraform-provider-whiter`, `whiter_workload` ve `whiter_setting` kaynakları ile `whiter_query` veri kaynağını sağlar. Kurulumu ve örneği [İngilizce sayfada](Automation.md#terraform-and-opentofu) yazılıdır.

## Yapay zekâ asistanları: `whiter-mcp`

![Erişim anahtarları, onaylar ve denetim kaydı](images/tr/desktop-assistants.webp)

`whiter-mcp`, Model Context Protocol sunucusudur. İstemci ayarı için örnek `mcp.json` dosyasındadır.

```bash
whiterctl tokens create asistan --scope operator --project web --mcp
whiter-mcp --cluster ev --mode operator
```

- `--mode operator` verilmezse asistan yalnızca bakabilir, hiçbir şeyi değiştiremez.
- Durdurma, yalıtma ve silme bir insan onaylayana kadar bekler.
- Her çağrı, işlem yapılmadan önce imzalı denetim kaydına yazılır. Yazılamazsa işlem yapılmaz.
- Asistan makinede komut çalıştıramaz, onay veremez ve yedek deposu oluşturamaz.

## Bilinmesi gereken sınırlar

- Kotalar açıklama dosyasıyla değiştirilebilir ama silinemez.
- Terraform sağlayıcısı onay beklediğini yalnızca günlükte söyleyebilir.
