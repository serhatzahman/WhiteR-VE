# Bilgisayarlarınızın yedeği

[English](Computer-Backups.md)

Sunucu, dizüstü ve masaüstü bilgisayarların dosyalarını da saklayabilir. Kümeyi yöneten `whiterctl` programı seçtiğiniz klasörleri parçalara böler ve yalnızca sunucuda olmayan parçaları gönderir. Aynı klasörün ikinci yedeği, az şey değiştiyse saniyeler sürer. Birkaç yedekte ortak olan dosyalar bir kez saklanır. Sunucuda her şey şifrelidir.

## İlk yedek

`whiterctl` Windows ve Linux'ta çalışır. Her [sürümde](https://github.com/serhatzahman/WhiteR-VE/releases) `whiterctl-…-windows-x64.zip` ve `whiterctl-…-linux-x86_64.tar.gz` adıyla bulunur. Arşivi açın ve programı o klasörde açtığınız bir terminalden çalıştırın ya da terminalin aradığı bir klasöre koyun. Hiçbir şey kurulmaz. Program imzalı olmadığı için Windows ilk çalıştırmada uyarabilir.

```bash
whiterctl login ev --endpoint https://192.168.1.10:8443 -u ayse     # bir kez
whiterctl pc backup "C:\Users\ayse\Documents" "C:\Users\ayse\Pictures"
```

- Bilgisayar kendi adıyla kaydedilir. `--name ayse-laptop` başka ad verir.
- `--exclude "*.tmp" --exclude node_modules` dosya ve klasörleri adına veya yoluna göre dışarıda bırakır. `*` her şeyin yerine geçer.
- Boyutu ve değişme zamanı geçen seferkiyle aynı olan dosyalar yeniden okunmaz. `--reread` hepsini okur.
- Kilitli veya okunamayan dosyalar atlanır, sayılır ve adları yazılır. Geri kalanı yine yedeklenir.
- Kısayollar (link) izlenmez, böylece hiçbir şey iki kez yedeklenmez.

Hesabın rolü **operatör** veya **yönetici** olmalıdır. Bilgisayar, ilk yedeğini gönderen hesaba aittir: Başkaları onu göremez, onun adıyla yedek gönderemez. Yöneticiler bütün bilgisayarları görür.

## Dosyaları geri alma

```bash
whiterctl pc list                                          # bilgisayarlar, yedekler, boyutlar
whiterctl pc files ayse-laptop --under Documents/mektuplar # en yeni yedekte ne var
whiterctl pc restore ayse-laptop --to D:\geri              # en yeni yedeğin tamamı
whiterctl pc restore ayse-laptop --to D:\geri --under Documents/mektuplar/2025 --snapshot 20261230T020000Z-1a2b
```

Hedef klasörde zaten bulunan dosyalara dokunulmaz; üzerine yazmak için `--overwrite` ekleyin. Her dosya değişme zamanıyla birlikte geri gelir. Bir bilgisayarın yedeği, aynı hesapla giriş yapılmış başka bir bilgisayara da geri yüklenebilir.

## Her gece kendiliğinden

Parola saklamamak için bilgisayara bir erişim anahtarı (token) oluşturun: `whiterctl tokens create laptop --scope operator`. Sonra komutu sisteme çalıştırtın.

**Windows** (Görev Zamanlayıcı; terminalde bir kez):

```powershell
setx WHITER_TOKEN "anahtar"
schtasks /Create /SC DAILY /ST 20:00 /TN "WhiteR yedek" /TR "whiterctl pc backup C:\Users\ayse\Documents --cluster ev"
```

**Linux** (`crontab -e`):

```bash
0 20 * * * WHITER_TOKEN=anahtar whiterctl pc backup /home/ayse --exclude .cache --cluster ev
```

## Sunucu tarafı

Web arayüzünde **Yedekleme > Bilgisayarlar** bölümü bilgisayarları, en yeni yedeğin zamanını, kapladıkları yeri ve okunamayan dosya sayısını gösterir. Yedekler ve bilgisayarlar oradan silinebilir.

- `whiterctl pc settings --keep 30` her bilgisayardan kaç yedek saklanacağını belirler. Yenisi gelince eskiler silinir. Varsayılan 30'dur.
- `whiterctl pc settings --dir /depo/bilgisayarlar` yedeklerin yerini seçer. Yeri bol bir depolama havuzu iyi bir seçimdir. Seçilmezse sunucunun veri dizinindeki `computers` klasöründe dururlar (`whiterd` için `--computer-dir`).
- `whiterctl pc delete ayse-laptop --snapshot KİMLİK` tek yedeği siler; `--snapshot` olmadan bilgisayarı her şeyiyle siler.

## Bilinmesi gereken sınırlar

- Telefon için program yoktur. Telefondaki fotoğraflar sunucuya [paylaşılan klasörle](Paylasilan-Klasorler.md) veya [uygulama mağazasındaki](Uygulamalar.md) Nextcloud, Immich gibi bir uygulamayla gelir ve iş yüküyle birlikte yedeklenir.
- Bu bir dosya yedeğidir, sistem yedeği değildir: Windows'un kendisi, kurulu programlar ve açık veritabanları bununla çalışır hâle geri gelmez. Okunurken açık olan dosya yarı değişmiş saklanabilir.
- Windows izinleri (ACL), alternatif veri akışları ve linkler saklanmaz. Linux'ta izin bitleri saklanır, dosya sahipleri saklanmaz.
- Bilgisayar yedekleri tek sunucunun tek dizinindedir. İş yüküyle birlikte taşınmazlar ve kümenin yedekleme planlarına dâhil değildirler. O dizin kaybolursa yedekler de kaybolur: Aynalı (mirror) bir havuza koyun veya başka yere kopyalayın.
- Dizin değiştirilirse eski yedekler eski yerde kalır ve biri yeni dizine taşıyana kadar görünmez.
- Şifreleme anahtarı sunucunun şifreli kayıtlarındadır. [Sunucu ayarlarının arşivini](Yedekleme.md) ve kasa parolasını saklayın: Sunucu kaybolursa onlar olmadan bu yedekleri kimse okuyamaz.
- Bir bilgisayar uzun süre yedek göndermediğinde henüz uyarı gelmez; yalnızca web arayüzünde satırı yedi günden sonra renk değiştirir.

```bash
cargo test -p whiter-api --test api_integration computers
cargo test -p whiter-cli the_files_of_a_computer
```
