# Users and sign-in

[Türkçe](Kullanicilar.md)

![Users, projects, and sign-in with another account](images/en/desktop-access.webp)

## Users

Under **Settings > Projects & access** in the desktop app, **Settings > Users** in the web interface, **Menu > Users** on the phone, or with the command line:

```bash
whiterctl users add anna --role operator --project home    # asks for the first password
whiterctl users list
whiterctl users set anna --role read_only
whiterctl users reset anna                                 # a new password for the next login
```

| Role | May |
| --- | --- |
| Read only | see the workloads of the chosen projects |
| Operator | create, change, start, and stop them, too |
| Administrator | everything, also hosts, storage, networks, and other users |

The first password is good for one login, after which everybody chooses their own. Disabling somebody ends all their sessions and access keys at once. Somebody who has lost the phone with the second factor gets a new start with `users reset --forget-second-factor`.

## Passkeys

A passkey lets you log in to the web interface with a fingerprint, a face, or a security key instead of the password. **Settings > Account > Passkeys > Add** asks for your password once more and then lets the browser make the passkey. The login page then has **Log in with a passkey**, and the browser asks which account.

- Browsers only offer passkeys on a page that is opened under a name, with a certificate they trust. That is the case with the name of the host in Tailscale (`*.ts.net`) and its certificate, or with a domain and certificate of your own. It is not the case by IP address or behind the warning about the certificate.
- A passkey only works under the name it was made for, and only in the web interface. The apps and `whiterctl` keep using the password or a token.
- The authenticator has to check who holds it (fingerprint, face, or PIN), so no code of the second factor is asked for.
- Up to ten per account. Removing one here does not delete it on the device. **Reset password** with **Also remove the second factor** removes all passkeys of a user as well, for a lost phone.
- Accounts whose password a directory knows cannot add passkeys.

## With an account of Google, Microsoft, or your company

People can sign in with an account that they already have (OpenID Connect). Passwords keep working next to it.

1. Register an application of the type **Web** at the provider: in the [Google Cloud console](https://console.cloud.google.com/apis/credentials) under **OAuth client ID**, at Microsoft in **Entra ID > App registrations**, or in Keycloak, Authentik, Authelia, and the like.
2. Enter the address for the way back that WhiteR VE shows, for example `https://ve.example.com:8443/api/v1/auth/sso/callback`.
3. Enter the address of the provider, the client ID, and the secret under **Sign-in with another account**, next to the users.

| Provider | Address |
| --- | --- |
| Google | `https://accounts.google.com` |
| Microsoft | `https://login.microsoftonline.com/<tenant id>/v2.0` |
| Keycloak | `https://<address>/realms/<name>` |

There are two ways for a person to get in:

- They have a user here already, log in with their password once, and choose **Connect** in their account settings.
- **Create users at their first sign-in** makes a user for everybody with an address of the allowed e-mail domains, with the role and the projects that you choose. Never allow a domain such as `gmail.com`, or the whole world can get in.

The login page then has another button. The apps and `whiterctl login home --browser` open the browser for it. The app shows a code, and the browser asks for it, so that nobody can be tricked into signing in for somebody else.

## With Active Directory or LDAP

People can also sign in with the name and password that a directory knows. They type both into the usual form. Set it up next to the users under **Sign in with a directory**, or with `whiterctl`:

```bash
whiterctl directory set ldaps://dc.example.org --base-dn "dc=example,dc=org" \
  --bind-dn "cn=whiter,ou=services,dc=example,dc=org" --user-attribute sAMAccountName \
  --admin-group "CN=WhiteR Admins,OU=Groups,DC=example,DC=org" \
  --role operator --project web          # asks for the password
whiterctl directory test ayse          # is she found, and what would she get?
```

- The direct members of the **admin group** are administrators. Name the group in full, the way the directory does. `whiterctl directory test` shows the groups of somebody that way. Everybody else gets the role and the projects of `--role` and `--project`. Without `--role`, only the group can sign in.
- `sAMAccountName` is the attribute of Active Directory. Most others use `uid`, which is the default.
- Passwords only travel over TLS: `ldaps://`, or `ldap://` with a server that switches to TLS after connecting. `--ca-file` names the certificate that has signed the one of the server, if no public authority has.
- Users that were made here keep their own passwords. The directory is only asked about names that have no user here yet, or whose user it has made.
- What somebody may do is decided when they log in. Taking them out of the directory or of the group counts from their next login on, and a session that runs already goes on for up to an hour. Disable the user here to end it at once.

## Limits to know

- Google only accepts an address with a name for the way back, not one such as `192.168.1.10`. The name of the host in Tailscale (`*.ts.net`) works, and so does a domain of yours that leads to an address in the local network.
- The person's browser has to reach the server at that address, and the server has to reach the provider.
- Groups of the provider do not become roles. Removing somebody there does not end their sessions here. Disable the user as well.
- The second factor of WhiteR VE is not asked for with these accounts. Turn on that of the provider.
- The settings of the provider are not on the phone.
