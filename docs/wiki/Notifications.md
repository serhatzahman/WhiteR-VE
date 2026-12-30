# Notifications

[Türkçe](Bildirimler.md)

WhiteR VE tells you when something goes wrong: on the phone, in the desktop app, on the command line, by e-mail, and through services such as Telegram.

| You hear about | |
| --- | --- |
| Hosts | A host does not answer any more, or answers again |
| Disks and storage | A disk reports that it is failing, a storage pool is not available or [will be full within 14 days](Storage-and-Imports.md#when-will-it-be-full) |
| Power | The [power has failed](Power-Failures.md), is back, or the host shuts down |
| Alert rules | Processor, temperature, or used storage has been above your limit for long enough, and when it is normal again |
| Workloads | Something that should run has stopped and could not be started again |
| Applications | There is a [newer version](Apps.md#updating), or an update did not work and was taken back |
| Backups | A planned backup, its copy to the second repository, or its test has failed |
| Approvals | Somebody waits for you |
| Cluster | Anything else that needs a person |

Everybody only hears about their own projects, and nobody about their own requests. The last 200 notices are kept. While a problem goes on, it is told once.

## On the phone

<img src="images/en/phone-notifications.webp" alt="Notifications of the Android app" width="270">

Choose under **Settings > Notifications** in the [Android app](Android-App.md):

- **Every 15 min**: the phone asks now and then. This uses hardly any battery.
- **At once**: the phone stays connected and tells you within seconds. Android shows a quiet notification as long as it does. The app asks to use the battery without limits, because Android would cut the connection while the phone sleeps.

The phone talks only to your own server, with its certificate check and through its WireGuard tunnel if there is one. No service of Google or anybody else is involved. It uses an access key of its own that can read notices and nothing else, so that a lost phone opens nothing, and so that it works although the login has ended. The key is in the list of access keys and can be deleted there. A new password ends it, too, until you log in again on the phone.

The locked phone only shows that something needs your attention.

## In the desktop app and on the command line

In the desktop app the notices are behind the bell.

```bash
whiterctl notices             # the last ones
whiterctl notices --follow    # and new ones as they happen
```

Programs ask `GET /api/v1/notices?after=<last number>&wait=300`, which answers as soon as there is something new. A token for it is made with `whiterctl tokens create monitor --scope notices`.

## By e-mail

The server sends its notices with a mail account of yours. In the desktop app this is under **Settings > Alerts & energy**, in the web interface and on the phone in the settings. With the command line:

```bash
whiterctl mail set --host smtp.gmail.com --username me@gmail.com --from me@gmail.com --to me@gmail.com
whiterctl mail test
```

Google and Microsoft want an app password instead of the usual one. The password is kept in the vault. **Only what is urgent** (`--critical-only`) leaves out good news and small things. In a cluster only one host sends each notice.

## Telegram, Discord, Slack, ntfy, Gotify

A file such as `/etc/whiter/webhooks.json`, which only root may read (`chmod 600`):

```json
[
  { "name": "phone", "kind": "telegram", "url": "https://api.telegram.org/bot<TOKEN>/sendMessage", "telegram_chat_id": "123456" },
  { "name": "ntfy", "kind": "ntfy", "url": "https://ntfy.sh", "ntfy_topic": "a-name-nobody-guesses" },
  { "name": "team", "kind": "discord", "url": "https://discord.com/api/webhooks/..." }
]
```

Name it with `--webhooks /etc/whiter/webhooks.json` or `WHITER_WEBHOOKS` in `/etc/whiter/whiterd.env`, on every host of a cluster, and restart `whiterd`. The names and reasons in the notices then go to that service, in English. Only public `https` addresses are allowed.

## To a log server (syslog)

Companies often collect the logs of all their systems in one place. **Log server (syslog)** next to the alerts, or `whiterctl syslog set logs.example.org --protocol tcp`, sends who did what (the audit log) and what people are told about to such a server, in the format of RFC 5424. The cluster has one setting, and every host sends what it has seen itself. `whiterctl syslog test` sends a line to see whether it arrives.

## Alert rules

Rules are made under **Settings > Alerts & energy** in the desktop app, or in the settings of the phone. A rule tells you once when the value has been above the limit for the chosen time, and once when it has been below it for as long.

## Limits to know

- If all hosts are off or without internet, nobody can tell you. Let something outside watch the server for that.
- In a deep sleep the phone may notice a broken connection only after some minutes. It asks again every quarter of an hour in any case.
- Some manufacturers stop apps in the background whatever is allowed. Then **Every 15 min** or a service such as ntfy is more reliable.
