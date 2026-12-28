# Power failures

[Türkçe](Elektrik-Kesintisi.md)

With an uninterruptible power supply (UPS), the host notices when the power fails and shuts everything down in good order before the battery is empty. Without this, a UPS only delays the moment at which the host goes off in the middle of its work.

## Setting it up

Connect the data cable of the UPS (USB) to the host. Then open **Settings > Hosts** in the desktop app, **Settings > Server** in the web interface, or **Menu > Hosts** on the phone. With the command line:

```bash
whiterctl ups set --min-charge 30                # most devices of APC, Eaton, and CyberPower
whiterctl ups set --driver nutdrv_qx             # many cheaper ones
whiterctl ups show
```

If several hosts use one UPS, connect the cable to one of them, or to a NAS. The others ask over the network:

```bash
whiterctl ups set --host 192.168.1.5 --ups-name ups --node node-2
```

A NAS from Synology or QNAP can answer such questions if its settings for the UPS allow it.

## What happens

1. The power fails, and you get a [notification](Notifications.md).
2. When the battery is below the chosen charge, after the chosen minutes, or when the UPS says that it is nearly empty, the host shuts down all workloads in good order and then itself.
3. If the power comes back before that, everything goes on.

**Then switch off the outlets** (`--cut-outlets`) lets the UPS switch itself off at the end. It turns its outlets on again when the power is back, and the host starts, if its firmware is set to start with the power. Everything else on the UPS goes off as well.

Try it once: pull the plug of the UPS, not that of the host, and watch `whiterctl ups show`.

## What a host needs

Hosts from the ISO of version 0.6.0 or later have the drivers. On others: `apt install nut-server`. WhiteR VE starts the driver by itself and needs no configuration of Network UPS Tools.

## Limits to know

- Leave enough charge for the shutdown. Large VMs take minutes.
- Routers and switches need the UPS as well, or no notification leaves the house and other hosts cannot ask.
- If the UPS or the other computer stops answering, the host only shuts down if the power had already failed before.
- This has been tested with the simulated device of Network UPS Tools, not yet with a real UPS.
