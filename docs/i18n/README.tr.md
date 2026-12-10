<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Claude Code ve Codex ajanlarını kendi makinelerinizde, tek bir CLI ve yerel Mac uygulamasıyla çalıştırın.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#kurulum)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#beş-dakikada-başlangıç)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Español](README.es.md) · [Português](README.pt-BR.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · **[Türkçe](README.tr.md)**

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="Araç farkını ve birden çok sunucudaki ajanları gösteren sohbet görünümü">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Explorer ve ileti alanında dosya başvuruları bulunan sohbet görünümü">
</picture>

<details>
<summary>Sohbet içi onaylar ve makine grubunun gelen kutusu</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="Numaralı seçenekleri olan sohbet içi onay kartında duraklatılmış sohbet">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="Birden çok sunucu, birim ve insan kararı gösteren ana pencere">
</picture>

</details>

## Neler yapar?

- **Ajanları çalışır tutar.** macOS ve Linux üzerinde tmux oturumlarını (birimleri) yerel olarak veya ssh üzerinden yönetin. Aracı hizmet, Airship hesabı veya Airship arka plan süreci gerekmez.
- **Yerel sohbet arayüzü sunar.** Konuşmaları okuyun, araç farklarını inceleyin ve onay isteklerini sohbet içinde yanıtlayın. Terminal bir tık uzaktadır. Yerel dosyaları gezip sohbete sürükleyin; uzak yüklemeler CLI üzerinden yapılır.
- **İlginizi bekleyenleri toplar.** İnsan kararları, izin iletişim kutuları ve hatalar tek gelen kutusundadır. Ajanlar önerir, insanlar yanıtlar, yanıtlar aynen iletilir.
- **İşi makineler arasında dağıtır.** Birimleri kapasiteye göre yerleştirin, Git worktree kullanın ve çalışma alanlarını, oturumları ve kararları sunucular arasında taşıyın. Ön kontroller, hedef doğrulaması ve güvenli olduğunda geri alma uygulanır.
- **Bağlamı ve iş akışını yönetir.** Claude bağlamını kaydedilmiş bir devir notuyla yenileyin; Codex bağlamını belirlenen eşikte sıkıştırın. Hazır framework'ü veya kendi framework'ünüzü kullanın.
- **Klavyeyle hızlı kullanım sağlar.** Mac uygulamasında menüler, ipuçları ve komut paleti kısayolları gösterir. Aranabilir başvuru listesini açmak için ⌘/ tuşlarına basın.

## Kurulum

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

Kurulumu önceden incelemek için:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Tick işlemlerini kendiniz yönetmek için `init --no-scheduler` kullanın. Sonraki `init` bu tercihi korur; `init --scheduler` zamanlamayı yeniden açar. Kurulum, entegrasyonları `~/.airship/install.json` dosyasına kaydeder. `uninstall --keep-data`, kayıtlı ve değiştirilmemiş entegrasyonları kaldırır; açık bir istek olmadan çalışan birimleri kaldırmayı reddeder. Bkz. [kurulum ve kaldırma](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### Mac uygulaması

**macOS 15+** gerekir. [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest) üzerinden `Airship-<version>.dmg` dosyasını indirin, Airship'i Applications klasörüne sürükleyin, kurulu kopyayı açıp **Install and set up** seçeneğini seçin. Uyumlu CLI birlikte gelir; Airship CLI ve tmux kontrol edilir ve eksik bağımlılıklar açıklanır. Settings → Appearance altında System, Light veya Dark seçebilirsiniz.

Homebrew için sürümün cask dosyasını indirip yerel dosyayı kurun:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

Bkz. [yerel cask kullanımı](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). DMG ve cask için yayımlanmış imzalı bir sürüm gerekir; imzasız CI çıktıları geliştirme içindir. Kaynaktan derleme Swift 6 ve macOS SDK gerektirir; uygulama testleri ve universal sürümler için tam Xcode kurulumu gerekir:

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Kaynak derlemeleri varsayılan olarak ad-hoc imzalanır. Bkz. [uygulama kılavuzu](../../app/AGENTS.md), [tasarım sistemi](../../docs/design/system.md) ve [sentetik önizleme düzeneği](../../app/Preview/README.md). Yukarıdaki tüm ekran görüntüleri sentetik veri kullanır.

## Beş dakikada başlangıç

Kimlik bilgileri veya ajan CLI'si olmadan iş akışını deneyin. Tur geçici birimler ve dosyalar oluşturur, kararları ve yanıtların aynen iletilmesini gösterir, ardından temizler:

```sh
airship tour --runtime stub
```

Gerçek işler için çalışma ortamınızda kimlik doğrulaması yapıp bir depo içinden çalıştırın:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Codex için `--runtime codex` kullanın. Mevcut bir ssh takma adıyla makine ekleyin (`worker-ssh` yerine kendi takma adınızı yazın):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add`, Airship'i dağıtır; çalışma ortamının kurulumu ve oturum açma işlemi size aittir. Önce `airship move check helper --to box-a`, sonra `airship move helper --to box-a` çalıştırın. `airship evacuate box-a --dry-run` tahliye planını gösterir; özellikle istenmedikçe orkestratörler dahil edilmez. Bkz. [taşıma ve kurtarma](../../docs/spec/moves.md).

## İzinler

Her sunucu varsayılan olarak **Asks first (önce sor)** (`ask`) modundadır. Claude `acceptEdits` kullanır: sıradan düzenlemeler yapılabilir, izin kapsamı dışındaki komutlar onay ister. Codex, workspace-write korumalı alanını ve istek üzerine onayları kullanır. İletişim kutuları işi duraklatıp ilginizi bekleyen olarak görünür; etkileşimsiz iş hatları bir yanıt beklemek yerine reddedilen işlemleri sonuçlarında bildirir.

**Full Access (gözetimsiz)**, çalışma ortamının onaylarını ve korumalı alanını kaldırır. Araçlar, kimlik bilgileri ve ağ hizmetleri dahil kullanıcınızın erişimine sahip olur. Bu seçim sunucu bazındadır; yalnızca insanların yanıt vermesini sağlayan koruma, güvenlik amaçlı bir korumalı alan değildir. Açmadan önce inceleyin:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Değişiklikler yeniden başlatmada uygulanır: `--apply idle` aynı konuşmanın sonraki hazır noktasını bekler; `--apply now` mevcut turu keser. `--apply` olmadan izinlerin gevşetilmesi sonraki yeniden başlatmayı bekler. O zamana kadar birimin rozetini kontrol edin. Yerinde devralınmış oturumlar atlanır; erişilemeyen sunucular son politikalarını korur ve güncelliğini yitirmiş olarak görünür. Taşımalar hedefin politikasını kullanır. **Auto-review (otomatik inceleme)** (`auto`), destekleniyorsa çalışma ortamının onay incelemesini kullanır; yoksa `ask` moduna döner. Uygulamadaki sunucu Permissions paneli aynı kontrolleri ve etkilerini gösterir. Bkz. [izin modları](../../docs/spec/config.md#6-permission-modes-and-full-access).

## Framework'ler

Birlikte gelen `default` framework; orkestrasyon yönergeleri, build/review/resolve/gate iş hatları, kademeler, çalıştırıcılar, bağlam yenileme metinleri ve tick kontrolleri sunar. `airship role ls` ve `airship framework describe` ile inceleyin. Orkestratör işi koordine eder; iş hattı sınırları belirli bir görevi yürütür; ajan genel bir oturumdur. Orkestratörlerde bağlam yenileme açıktır; iş hatları karar isteyemez. Tick sağlık, iletim, yeniden başlatma ve framework kontrollerini yapar; `tick --fast` sık kontrolleri çalıştırır.

`framework new` ile bileşenleri genişletin, `framework eject` ile bağımsız tam bir kopya oluşturun veya `framework use` ile dizin seçin. `airship framework use none`, oturumları, kararları, yenilemeyi ve taşımayı korur. Sıradan komut iş hatlarını `airship lane run checks -- make test` ile çalıştırın. Bkz. [framework örneği](../../docs/framework-example.md).

## Ajanlardan ve betiklerden yönetim

`airship guide`, yönergeleri çağırana ve kuruluma göre uyarlar. `airship commands --json`, komutları, bayrakları, şemaları ve `agent_safe` üst verisini sunar. Doğrudan tmux'a yazmak yerine hazır olma kontrolünü kullanın:

```sh
airship start worker --runtime codex --worktree --json
airship wait worker --until ready --timeout 60 --json
airship send worker --text "Review the tests" --queue --json
# Adopt an existing pane listed in status.
airship adopt default:%7 --as existing --in-place --json
# Outside agents request a human answer and poll for it.
airship ask --as nightly --question "Run the extended checks?" --rec "Run them" --json
airship decisions get "$decision_id" --wait 60 --json
```

`decision_id` değişkenini dönen id ile ayarlayın. Ajanlar asla kararları yanıtlamamalı veya operatör mesajları uydurmamalıdır. İnsanlar uygulamada veya harici bir kabukta `airship answer <decision-id> --accept --operator` ile yanıt verir.

JSON bir `airship/v1` zarfı kullanır: `ok`, `data`, `warnings` ve hatada `kind`, `code`, `message`, `hint` içeren `error`. Akışlar son zarftan önce olayları gönderir; durum takibi durdurulana kadar sürer. `attach` dışında komutlar etkileşimli girdi istemez. Çıkış kodu 0 başarıdır; 1–4 dahili hata, kullanım, kapasite ve bulunamama; 5–9 hazır olmama, ret, erişilememe, kısmi sonuç ve belirsizlik; 10–13 taşıma kurtarması veya ilerleme; 14 framework hatalarıdır. `error.code` ve ipuçlarını işleyin; yazma işlemlerini körü körüne tekrarlamayın. Bkz. [iletişim protokolü](../../docs/protocol.md) ve [CLI başvurusu](../../docs/cli.md).

## Modeller ve bağlam

Her çalışma ortamı varsayılan olarak kendi modelini seçer. Kurulu CLI'lerden id'leri öğrenin:

```sh
airship models ls
airship models defaults
airship models use claude '<model>' --role orchestrator
airship models use codex '<model>' --role lane
airship models ctx claude 70%
airship models ctx codex auto
# Only if discovery cannot determine your chosen model's window:
airship config set models.claude.windows '{"<model>": 200000}'
```

`<model>` yerine seçiminizi yazın. Sunucu varsayılanları için `--host box-a`, tek bir birim için `start --model` / `--effort` / `--ctx-limit` kullanın. `models ctx`, en büyük pencereyi değil yenileme/sıkıştırma eşiğini ayarlar. Pencere belirlenemezse `models.<runtime>.windows` değerini id'leri token sayılarına eşleyen bir JSON haritasına ayarlayın. Varsayılanlar sonraki başlatmaları etkiler; `airship set` mevcut birimi değiştirir. Bkz. [model ve bağlam çözümlemesi](../../docs/spec/config.md#7-models-and-context).

## Belgeler ve katkı

- [CLI başvurusu](../../docs/cli.md) · [JSON protokolü](../../docs/protocol.md)
- [Mimari](../../docs/spec/00-architecture.md) · [yapılandırma](../../docs/spec/config.md) · [çalışma ortamları](../../docs/spec/runtimes.md)
- [Framework örneği](../../docs/framework-example.md) · [taşıma](../../docs/spec/moves.md) · [Mac uygulaması](../../docs/spec/app.md) · [testler](../../docs/spec/testing.md)
- [Katkıda bulunma](../../CONTRIBUTING.md) · [ajan yönergeleri](../../AGENTS.md) · [çeviriler](../../docs/i18n/CONTRIBUTING.md)
- [Sürüm yayımlama](../../docs/releasing.md) · [gizli güvenlik açığı bildirimleri](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## Lisans

[MIT](../../LICENSE). Terminal bağımlılıklarının lisansları için [üçüncü taraf bildirimlerine](../../THIRD_PARTY_NOTICES.md) bakın. Marker tarafından geliştirilmiştir.
