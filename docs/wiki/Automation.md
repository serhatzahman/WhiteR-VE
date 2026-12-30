# Command line, descriptions, Terraform, and language models

[Türkçe](Otomasyon.md)

## `whiterctl`

```bash
whiterctl login home --endpoint https://node-1:8443 --endpoint https://node-1.tailnet.ts.net:8443 -u admin
whiterctl status
whiterctl vm list
whiterctl vm stop 120
whiterctl snapshots take 120         # and list, restore, delete
whiterctl history 120 --range week  # what it has used
whiterctl networks --addresses      # who has which address
whiterctl approvals list            # what others want to do
whiterctl approvals approve 3f2a    # the beginning of the id is enough
whiterctl apps install jellyfin --project web --pool tank   # from the app store
whiterctl notices --follow          # what goes wrong, as it happens
whiterctl workloads grow 120 --disk disk0 --size 80         # a larger disk
whiterctl workloads clone 120 125 test --snapshot clean     # a copy of an earlier state
whiterctl shares list               # and save, set-account: network drives
whiterctl users list                # and add, set, reset
whiterctl ups show                  # battery of the host
whiterctl update --install          # a new version
whiterctl workloads stop --tag test # everything with a tag
whiterctl storage                   # pools, and when they will be full
whiterctl apps updates              # which applications have a newer version
whiterctl checkup                   # what is wrong with a host, worst first
whiterctl support-bundle host.tar.gz  # what somebody who helps needs, without passwords
whiterctl pools show rpool          # and mirror, detach, replace, check, monthly: the disks of a pool
whiterctl bin list                  # and restore, empty: deleted workloads that can come back
whiterctl workloads delete 120 --keep-days 7                # into the recycle bin
whiterctl workloads policy 120 --autostart on --start-order 1 --start-delay 60   # when it starts after its host
whiterctl workloads cpu 120 --limit 150 --weight 200 --cores 0,1    # how much processor it gets
whiterctl devices                   # cards that a VM can get, and shared graphics cards
whiterctl workloads attach 120 --usb 046d:c52b              # and --pci, detach
whiterctl uplink                    # and set: the network cards of the host, also as a bond
whiterctl backup protection         # the 3-2-1 score of every workload
whiterctl pc backup ~/Documents     # and list, files, restore: the files of this computer
whiterctl syslog set logs.example.org --protocol tcp        # and show, test, remove
whiterctl directory set ldaps://dc.example.org --base-dn dc=example,dc=org --role operator
whiterctl update-all start          # and status, stop: one host after the other
whiterctl recovery list             # and copies, add, try, run, clean-up: plans for a disaster
whiterctl api GET cluster/energy    # everything that has no command of its own
```

[Looking after a host](Looking-After-a-Host.md) and [Backups of your computers](Computer-Backups.md) describe the new commands with examples.

The first address that answers is used. If a certificate is not signed by a known authority, its fingerprint is shown once and only this certificate is accepted from then on. `whiterctl login home --browser` signs in with [another account](Users.md). `-o json` is for programs. Scripts use `WHITER_ENDPOINT` and `WHITER_TOKEN` with a token of `whiterctl tokens create`.

## Descriptions: `whiterctl apply`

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
settings:
  backup_plans:
    nightly: { repository: vault, calendar: "0 2 * * *", timezone: Europe/Istanbul }
```

`whiterctl plan -f cluster.yaml` shows what would change, and `whiterctl apply` does it. `whiterctl export` describes what exists. What a description leaves out stays as it is, and nothing is deleted only because it is missing. Changes that destroy data need `--allow-data-loss`.

## Terraform and OpenTofu

`terraform-provider-whiter` speaks version 6 of the plugin protocol. It has the resources `whiter_workload` and `whiter_setting` and the data source `whiter_query`. To use it without a registry, name its directory in `~/.terraformrc` or `~/.tofurc`:

```hcl
provider_installation {
  dev_overrides { "whiter/whiter" = "/opt/whiter/bin" }
  direct {}
}
```

```hcl
terraform {
  required_providers { whiter = { source = "whiter/whiter" } }
}

provider "whiter" { cluster = "home" }

resource "whiter_workload" "shop" {
  vmid       = 120
  project_id = "web"
  name       = "shop"
  kind       = "lxc_ct"
  vcpus      = 2
  memory_mib = 1024
  container = {
    template = "debian-12.tar.zst"
    disk     = { size_gib = 8, pool = "tank" }
    nics     = [{ bridge = "vmbr0" }]
  }
}
```

## Language models: `whiter-mcp`

![Access keys, approvals, and the audit log of AI assistants](images/en/desktop-assistants.webp)

`whiter-mcp` is a server for the Model Context Protocol. `mcp.json` is an example for the settings of a client. It speaks the revision 2026-07-28 and, for clients that begin with `initialize`, 2025-11-25 and 2025-06-18.

```bash
whiterctl tokens create assistant --scope operator --project web --mcp   # goes to WHITER_TOKEN
whiter-mcp --cluster home --mode operator                                # standard streams
WHITER_MCP_TOKEN=... whiter-mcp --http 127.0.0.1:8765                    # http://127.0.0.1:8765/mcp
```

- It uses what `whiterctl login` has saved about the cluster. That login ends after an hour, so give it a token of its own in `WHITER_TOKEN`, in the settings of the client and not in a file that others see.
- It only has tools that change nothing unless it runs with `--mode operator`. The rights of the token count as well.
- Stopping, isolating, and deleting waits until another person approves it with `whiterctl approvals`, even if the cluster does not ask for it. If the model gives up waiting and tries again, the same request is used. `--require-jit-destructive=false` leaves it to the cluster.
- Every call is written to the signed audit log before anything happens, marked as done by a model. If that is not possible, nothing happens.
- A model can neither run commands in a workload, nor approve something, nor create a repository, because it would see the recovery key.

## Limits to know

- Quotas can be changed with a description, but not deleted.
- The Terraform provider can only say in the log that it waits for an approval.

```bash
cargo test -p whiter-cli -p whiter-mcp -p whiter-iac
WHITER_TEST_TOFU=/usr/bin/tofu cargo test -p whiter-iac opentofu
```
