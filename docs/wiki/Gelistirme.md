# Geliştirme

[English](Development.md)

## Kod düzeni

| Klasör | İçeriği |
| --- | --- |
| `crates/whiter-daemon`, `whiter-api`, `whiter-core`, `whiter-audit` | Sunucu programı `whiterd`, API, veritabanı, imzalı denetim kaydı |
| `crates/whiter-kvm`, `whiter-lxc`, `whiter-oci`, `whiter-container`, `whiter-guest-agent` | Sanal makineler, sistem konteynerleri, Compose stack'leri |
| `crates/whiter-storage`, `whiter-backup`, `whiter-migrate` | Depolama havuzları, yedekler, içe aktarma ve katalog |
| `crates/whiter-net`, `whiter-proxy` | Ağlar, güvenlik duvarı, WireGuard, Tailscale, ters proxy |
| `crates/whiter-cluster`, `whiter-ha`, `whiter-host` | Küme, yüksek erişilebilirlik, sunucu güncellemeleri ve algılayıcılar |
| `crates/whiter-installer`, `scripts/iso` | Kurulum programı ve kurulum ISO'sundaki öbür parçalar |
| `scripts/server`, `scripts/systemd` | Sunucu paketinin kurulurken yaptıkları ve servis dosyaları |
| `crates/whiter-cli`, `whiter-iac`, `whiter-mcp` | `whiterctl`, Terraform sağlayıcısı, MCP sunucusu |
| `crates/whiter-client`, `whiter-console`, `whiter-ffi` | Uygulamaların ortak kodu |
| `crates/whiter-web` | Web arayüzü |
| `apps/desktop`, `apps/android` | Uygulamalar |

## Kurallar

Projede WebView ve Go yoktur. `crates/whiter-web` içindeki [web arayüzü](Web-Arayuzu.md) elle yazılır, derleme adımı yoktur ve dosyaları `whiterd` içine girer. Kodda ve testlerde `.unwrap()` ve `.expect()` kullanılmaz. Bütün kurallar [`whiter-rules.md`](https://github.com/serhatzahman/WhiteR-VE/blob/master/.agent/rules/whiter-rules.md), mimari ve yol haritası [`.agent/workflows`](https://github.com/serhatzahman/WhiteR-VE/tree/master/.agent/workflows) içindedir.

## Her değişiklikten önceki denetimler

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd apps/android && ./gradlew testDebugUnitTest assembleDebug lintDebug
```

Bunlar Windows'ta ve Linux'ta hazırlık gerektirmeden çalışır. Root, KVM veya gerçek servis isteyen testler kendiliğinden atlanır. Nasıl çalıştırılacakları [İngilizce sayfalarda](Development.md#tests-with-real-virtual-machines) yazılıdır.

## Sürümler

Paketleri [`scripts`](https://github.com/serhatzahman/WhiteR-VE/tree/master/scripts) klasöründeki betikler hazırlar: `package-server.sh` sunucuyu, `build-whiter-iso.sh` kurulum imajını, `package-desktop-windows.ps1`, `package-desktop-linux.sh` ve `package-android.ps1` uygulamaları, `package-cli.ps1` ve `package-cli.sh` de kişilerin bilgisayarları için komut satırı programını.

Sunucular kendilerini yalnızca sürüm anahtarıyla imzalanmış paketlerle günceller. İmzayı [`sign-release.sh`](https://github.com/serhatzahman/WhiteR-VE/blob/master/scripts/sign-release.sh) atar, anahtarın açık kısmı [`update.rs`](https://github.com/serhatzahman/WhiteR-VE/blob/master/crates/whiter-api/src/update.rs) içindeki `RELEASE_KEY` değeridir. Kendi derlemesini yayınlayan kişinin oraya kendi anahtarını koyması gerekir. Android de bir güncellemeyi ancak öncekiyle aynı anahtarla imzalandıysa kabul eder. İki anahtarı da güvenli bir yerde, deponun dışında saklayın.

## Bu wiki

Sayfalar [`docs/wiki`](https://github.com/serhatzahman/WhiteR-VE/tree/master/docs/wiki) klasöründedir ve orada değiştirilir. `scripts/publish-wiki.sh` onları GitHub'ın wiki bölümüne kopyalar.
