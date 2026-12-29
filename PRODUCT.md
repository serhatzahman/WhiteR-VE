# Product

<!-- impeccable:product-schema 1 -->

## Platform

adaptive

## Users

People who run their own servers: at home, in a small company, or for a few customers. They look at the interface for a few seconds several times a day to see whether everything runs, and stay longer to create, move, repair, or restore something. The desktop app and the browser are used at a desk, the phone app on the way and when something happens at night. (Inferred from the features and the documentation, not from interviews.)

## Product Purpose

WhiteR VE manages virtual machines, containers, and Compose stacks on one's own hosts. It succeeds when a person sees at a glance what runs where and what needs an answer, and can act on it without a manual.

## Positioning

A platform like Proxmox VE written in Rust, with real apps for Windows, Linux, and Android instead of a web page only. The web interface opens only through one's own VPN. Whatever destroys something can wait for the approval of a second administrator, also when an AI assistant asks for it.

## Operating Context

One to several hosts, each with a handful to some dozens of workloads. Workloads have a number (`vmid`), a kind (KVM, LXC, Compose), a project, and a network. Networks lead from a network card or a tunnel to the workloads.

## Capabilities and Constraints

- Three clients with one look: web (hand-written HTML, CSS, and JavaScript without a build step or anything from other servers), desktop (`iced`), and Android (Jetpack Compose).
- English and Turkish everywhere. Turkish words are longer, and `ı`, `İ`, `ş`, `ğ` must exist in every font.
- The rules of the project are in `.agent/rules/whiter-rules.md`.

## Brand Commitments

- Name `WhiteR VE`, the rabbit emblem, and the wordmark with the subtitle `Virtual Environment`.
- Black, platinum, silver, and white: a dark theme on pure black (`#000000`, cards `#0C0C0D`) and a light theme on pure white, both with a black bar at the top and the metal of the logo on what can be done.
- Seven accents to choose from, each a metal of three stops: Platinum, Silver, Ice Blue, Emerald, Violet, Amber, Crimson.
- Lucide icons. No emojis.

## Evidence on Hand

Sample data of a made-up cluster is used for pictures and labeled as such. There are no customers, benchmarks, or testimonials to show.

## Product Principles

1. Every page says in a sentence how things are. What runs, where it runs, and what is wrong come before everything else.
2. A picture shows true proportions, or it is not drawn.
3. What cannot be undone asks first and says what it costs.
4. The same thing looks and is named the same in all three clients.

## Accessibility & Inclusion

Text has a contrast of 4.5:1 in both themes. Color never says something alone. Everything can be reached with the keyboard, touch targets are 48dp on the phone, and reduced motion is respected.
