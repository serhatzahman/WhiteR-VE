# Looking after a host

[Türkçe](Sunucu-Bakimi.md)

What keeps a host healthy after it has been set up: a checkup that says what is missing, disks that can be mirrored and replaced, a recycle bin for mistakes, and limits for workloads that take too much.

## Checkup

**Settings > Checkup** in the web interface gives every host a score out of 100 and lists what is wrong or not set up yet, worst first, each with a link to the place where it is fixed. The overview shows the lowest score of the cluster.

```bash
whiterctl checkup                     # --node host-2 for another host
```

It looks at virtualization in the firmware, the state and redundancy of the pools, when they were last checked, health and temperature of the disks, the first password, the second factor, backup plans and whether every workload has one, a repository somewhere else, the age of the newest backups, storage that is offline or nearly full, a storage pool that is missing as a whole, updates of the operating system, e-mail, the UPS, who may open the web interface, and new versions.

## Updates of the operating system

**Settings > Server** shows for every host how many updates of Debian wait and how many of them close security holes, and the checkup counts them. **Install** copies the running system, installs the updates into the copy, and the host uses the copy at its next restart. If the host does not come up properly within two minutes, it goes back to the system of before by itself. A host whose system is not on ZFS has no such copies and shows only the count: install with `apt full-upgrade` there. The host asks Debian once a day, so it needs a way to the package servers. The desktop app shows the same count under **Settings > Hosts**, and installs the updates through a new boot environment on that page.

## A file for whoever helps

**Settings > Checkup > Support bundle**, or `whiterctl support-bundle host.tar.gz`, writes one file with the logs of the host, the state of its disks and its network, and what the checkup has found. It holds no passwords and no keys. It does hold addresses and the names of disks, hosts, and workloads, so read it before you send it to somebody.

## Disks of a pool

**Storage > Disks** shows every ZFS pool with its disks, their errors, and the last check.

```bash
whiterctl pools                                  # all pools of the host
whiterctl pools show rpool                       # its disks
whiterctl disks                                  # disks that nothing uses, with their ids
whiterctl pools mirror rpool ata-Samsung_SSD_870_S5Y1 # a second disk for a pool with one
whiterctl pools replace tank sdb ata-WDC_WD40_K7  # a new disk in place of a failed one
whiterctl pools detach tank sdc                  # take a disk out of a mirror
whiterctl pools check tank                       # read everything and compare checksums
whiterctl pools monthly tank on                  # do that every month
```

- **Mirror**: a pool on one disk gets a second one, and survives the loss of either from then on. The new disk must be at least as large. Copying runs in the background while everything goes on.
- **The disk the host starts from**: a mirror of the system pool also gets the small partition with the boot loader, so that the host starts from either disk.
- **Replacing**: put the new disk in, replace, and take the old one out when the copying has ended. With a free bay the pool never has fewer copies than before.
- **Checks** find errors that nobody has read yet, and repair them from the other copy. The installer already checks the system pool every month.
- A disk that is not empty is only taken with `--erase`.

## Recycle bin

A deleted workload can stay for some days. It is stopped, keeps its disks and its number, and still counts against the quota of its project. The overview of the web interface lists what is in the bin.

```bash
whiterctl workloads delete 120 --keep-days 7     # 1 to 90 days
whiterctl bin list
whiterctl bin restore 120                        # back as it was, stopped
whiterctl bin empty 120                          # gone for good
```

The web interface offers seven days by itself. Without `--keep-days`, `whiterctl` deletes at once, as before.

## Order of starting

Workloads with **Start with the host** start when their host has started: lower numbers of **Start order** first, and after each one the host waits as long as its **Wait afterwards** says before it goes on. A database gets order 1 and a delay of 30 seconds, the application that needs it order 2.

```bash
whiterctl workloads policy 120 --autostart on --start-order 1 --start-delay 30
```

## Limits for the processor

```bash
whiterctl workloads cpu 120 --limit 150          # at most one and a half cores
whiterctl workloads cpu 120 --weight 200         # twice the share of others when the host is busy
whiterctl workloads cpu 120 --cores 2,3          # only on these cores of the host
whiterctl workloads cpu 120 --clear
```

Operators may set the limit. Weight and cores take from the workloads of others, and are for administrators.

## Cards and USB devices for a VM

```bash
whiterctl devices                                            # cards of the host, and how they can be shared
whiterctl workloads attach 120 --pci 0000:01:00.0            # a whole card
whiterctl workloads attach 120 --pci 0000:01:00.0 --vgpu nvidia-35   # a part of a graphics card
whiterctl workloads attach 120 --usb 046d:c52b               # a USB device by its numbers
whiterctl workloads detach 120 pci0
```

The web interface has the same under **More actions > Attach a device** of a VM.

## Two network cards as one

**Network > Network cards of the host**, or `whiterctl uplink set eno1 eno2 --mode active_backup`, connects the host through several cards, so that it survives the loss of a cable or a switch. `active_backup` needs nothing from the switch, `lacp` needs the ports of the switch set up for it, and `balance` shares the load without help of the switch. If the host has no connection after the change, it takes the change back by itself.

## Limits to know

- So far these functions were tried in a virtual computer, with real disks, network cards, containers, and a VM in it: the checkup, the file for helpers, making and breaking a mirror, replacing a failed disk, the regular check, the recycle bin, the order of starting, processor limits and chosen cores, two cards as one, and taking back a change to a card without a cable. On one real computer these were tried: the checkup, the file for helpers, the regular check, the recycle bin, the order of starting after a real restart, processor limits and chosen cores, and handing a USB device to a VM and taking it back. Not tried on real hardware yet: making a mirror and replacing a disk, the disks of the system pool of an installed host, two cards as one (`lacp` needs a switch that is set up for it), and handing a real card to a VM. Have a backup before you change the disks of a pool with data you need.
- Only ZFS pools have these disk functions. A pool that is a plain directory on some file system has none.
- Sharing a graphics card needs a card and a driver of its maker that can do it (NVIDIA vGPU with its licence, Intel GVT-g on older processors). It could not be tried without such hardware. Passing a whole card through needs IOMMU switched on in the firmware.
- The recycle bin keeps the disks, so deleting into it frees no room until the days are over.
- The delay between starts is waited for after a start has been asked for. It does not know whether the guest is ready.
- The limit for the processor works on VMs, containers, and stacks. Choosing cores can make a host slower as a whole if several workloads are tied to the same ones.

```bash
cargo test -p whiter-api --test api_integration host
cargo test -p whiter-host
```
