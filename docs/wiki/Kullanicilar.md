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

## Geçiş anahtarları

Geçiş anahtarı (passkey) ile web arayüzüne parola yerine parmak izi, yüz ya da güvenlik anahtarıyla giriş yaparsınız. **Ayarlar > Hesap > Geçiş anahtarları > Ekle** parolanızı bir kez daha sorar, ardından tarayıcı anahtarı oluşturur. Giriş sayfasında artık **Geçiş anahtarıyla giriş yap** bulunur ve tarayıcı hangi hesap olduğunu sorar.

- Tarayıcılar geçiş anahtarını yalnızca bir adla ve güvendikleri bir sertifikayla açılan sayfada sunar. Sunucunun Tailscale adı (`*.ts.net`) ve sertifikasıyla ya da kendi alan adınız ve sertifikanızla böyledir. IP adresiyle ya da sertifika uyarısının ardında böyle değildir.
- Geçiş anahtarı yalnızca oluşturulduğu ad altında ve yalnızca web arayüzünde çalışır. Uygulamalar ve `whiterctl` parola ya da anahtar (token) kullanmayı sürdürür.
- Kimlik doğrulayıcı, kimin tuttuğunu denetlemek zorundadır (parmak izi, yüz ya da PIN); bu yüzden ikinci adım kodu sorulmaz.
- Hesap başına en çok on tane. Buradan kaldırmak cihazdaki anahtarı silmez. **İkinci adımı da kaldır** seçiliyken **Parolayı sıfırla**, kayıp telefon için kullanıcının bütün geçiş anahtarlarını da kaldırır.
- Parolasını bir dizinin bildiği hesaplar geçiş anahtarı ekleyemez.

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

## Active Directory veya LDAP ile giriş

Kişiler, bir dizinin bildiği ad ve parolayla da girebilir. İkisini de her zamanki giriş formuna yazarlar. Kullanıcıların yanındaki **Dizin ile giriş** bölümünden veya `whiterctl` ile ayarlanır:

```bash
whiterctl directory set ldaps://dc.example.org --base-dn "dc=example,dc=org" \
  --bind-dn "cn=whiter,ou=services,dc=example,dc=org" --user-attribute sAMAccountName \
  --admin-group "CN=WhiteR Admins,OU=Groups,DC=example,DC=org" \
  --role operator --project web          # parolayı sorar
whiterctl directory test ayse          # bulunuyor mu, burada ne olur?
```

- **Yönetici grubunun** doğrudan üyeleri yöneticidir. Grubun adını dizindeki tam haliyle yazın. `whiterctl directory test` bir kişinin gruplarını bu haliyle gösterir. Diğer herkes `--role` ve `--project` ile verilen rolü ve projeleri alır. `--role` yoksa yalnızca o grup girebilir.
- `sAMAccountName` Active Directory'nin alanıdır. Diğerlerinin çoğu `uid` kullanır; varsayılan odur.
- Parolalar yalnızca TLS üzerinden gider: `ldaps://` veya bağlandıktan sonra TLS'e geçen sunucularda `ldap://`. Sunucunun sertifikasını genel bir otorite imzalamadıysa `--ca-file` imzalayan sertifikayı gösterir.
- Burada oluşturulan kullanıcılar kendi parolalarını korur. Dizine yalnızca burada henüz kullanıcısı olmayan veya kullanıcısını dizinin oluşturduğu adlar sorulur.
- Bir kişinin ne yapabileceği giriş yaptığı anda belirlenir. Onu dizinden veya gruptan çıkarmak bir sonraki girişinden itibaren geçerli olur; açık olan oturum en çok bir saat daha sürer. Hemen bitirmek için kullanıcısını burada kapatın.

## Bilinmesi gereken sınırlar

- Google dönüş adresi olarak yalnızca ad kabul eder, `192.168.1.10` gibi bir adres kabul etmez. Sunucunun Tailscale adı (`*.ts.net`) veya yerel adrese yönlenen kendi alan adınız kullanılabilir.
- Kişinin tarayıcısı sunucuya bu adresten, sunucu da sağlayıcıya ulaşabilmelidir.
- Sağlayıcıdaki gruplar role dönüşmez. Birini orada silmek buradaki oturumunu bitirmez; kullanıcısını burada da kapatın.
- Bu hesaplarla girişte WhiteR VE'nin ikinci adımı sorulmaz. Sağlayıcınınkini açın.
- Sağlayıcı ayarları telefonda yoktur.
