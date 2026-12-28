# Kullanıcılar ve giriş

[English](Users.md)

![Kullanıcılar, projeler ve başka hesapla giriş](images/tr/desktop-access.webp)

## Kullanıcılar

Masaüstü uygulamasında **Ayarlar > Projeler ve erişim**, web arayüzünde **Ayarlar > Kullanıcılar**, telefonda **Menü > Kullanıcılar** altındadır. Komut satırıyla:

```bash
whiterctl users add anna --role operator --project ev      # ilk parolayı sorar
whiterctl users list
whiterctl users set anna --role read_only
whiterctl users reset anna                                 # sonraki giriş için yeni parola
```

| Rol | Yapabildikleri |
| --- | --- |
| Salt okunur | seçilen projelerin iş yüklerini görür |
| Operatör | onları oluşturur, değiştirir, başlatır ve durdurur |
| Yönetici | her şeyi yapar; sunucular, depolama, ağlar ve diğer kullanıcılar dahil |

İlk parola tek giriş içindir, sonra herkes kendi parolasını seçer. Kullanıcı kapatılınca bütün oturumları ve erişim anahtarları hemen biter. İkinci adımın olduğu telefonu kaybeden biri için `users reset --forget-second-factor` kullanılır.

## Google, Microsoft veya şirket hesabıyla giriş

Kişiler zaten var olan bir hesapla girebilir (OpenID Connect). Parola da çalışmaya devam eder.

1. Sağlayıcıda **Web** türünde bir uygulama kaydedin: Google'da [Cloud konsolunda](https://console.cloud.google.com/apis/credentials) **OAuth client ID**, Microsoft'ta **Entra ID > App registrations**; Keycloak, Authentik ve Authelia gibi programlarda da benzeri vardır.
2. WhiteR VE'nin gösterdiği dönüş adresini oraya yazın, örneğin `https://ve.example.com:8443/api/v1/auth/sso/callback`.
3. Sağlayıcının adresini, istemci kimliğini ve gizli anahtarını kullanıcıların yanındaki **Başka hesapla giriş** bölümüne girin.

| Sağlayıcı | Adres |
| --- | --- |
| Google | `https://accounts.google.com` |
| Microsoft | `https://login.microsoftonline.com/<kiracı kimliği>/v2.0` |
| Keycloak | `https://<adres>/realms/<ad>` |

Bir kişinin girebilmesi için iki yol vardır:

- Burada zaten kullanıcısı vardır. Bir kez parolasıyla girer ve hesap ayarlarında **Bağla** der.
- **İlk girişte kullanıcı oluştur** açıktır. İzin verilen e-posta alan adlarından gelen herkese, seçtiğiniz rol ve projelerle kullanıcı açılır. `gmail.com` gibi herkese açık bir alan adına izin vermeyin, yoksa herkes girebilir.

Giriş sayfasına yeni bir düğme gelir. Uygulamalar ve `whiterctl login ev --browser` bunun için tarayıcıyı açar. Uygulama bir kod gösterir, tarayıcı o kodu sorar. Böylece kimse kandırılıp başkası adına giriş yaptırılamaz.

## Bilinmesi gereken sınırlar

- Google dönüş adresi olarak yalnızca ad kabul eder, `192.168.1.10` gibi bir adres kabul etmez. Sunucunun Tailscale adı (`*.ts.net`) veya yerel adrese yönlenen kendi alan adınız kullanılabilir.
- Kişinin tarayıcısı sunucuya bu adresten, sunucu da sağlayıcıya ulaşabilmelidir.
- Sağlayıcıdaki gruplar role dönüşmez. Birini orada silmek buradaki oturumunu bitirmez; kullanıcısını burada da kapatın.
- Bu hesaplarla girişte WhiteR VE'nin ikinci adımı sorulmaz. Sağlayıcınınkini açın.
- Sağlayıcı ayarları telefonda yoktur.
