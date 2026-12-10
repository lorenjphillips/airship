<!-- Translated from README.md; source-blob: cddcd73091015bb3be4bf84184792da26ced79ad -->
<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Execute agentes do Claude Code e do Codex nas suas próprias máquinas, com uma CLI e um app nativo para Mac.

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](../../LICENSE)
[![Platforms: macOS and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-lightgrey)](#instalação)
[![Rust 1.99](https://img.shields.io/badge/rust-1.99-orange?logo=rust)](../../rust-toolchain.toml)
[![Swift 6](https://img.shields.io/badge/swift-6-F05138?logo=swift&logoColor=white)](../../app/AGENTS.md)
[![Runtimes: Claude Code and Codex](https://img.shields.io/badge/runtimes-Claude%20Code%20%7C%20Codex-D97757)](#primeiros-passos-em-cinco-minutos)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen)](../../CONTRIBUTING.md)

[English](../../README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Español](README.es.md) · **[Português](README.pt-BR.md)** · [Deutsch](README.de.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [Tiếng Việt](README.vi.md) · [Türkçe](README.tr.md)

</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-chat-dark.png">
  <img src="../../docs/images/readme-chat-light.png" alt="Chat com diff de ferramenta e agentes em vários hosts">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-explorer-dark.png">
  <img src="../../docs/images/readme-explorer-light.png" alt="Chat com Explorer e referências a arquivos no campo de mensagem">
</picture>

<details>
<summary>Aprovações no chat e caixa de entrada da frota</summary>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-approval-dark.png">
  <img src="../../docs/images/readme-approval-light.png" alt="Chat pausado em um cartão de aprovação com opções numeradas">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/images/readme-hosts-dark.png">
  <img src="../../docs/images/readme-hosts-light.png" alt="Janela principal com vários hosts, unidades e decisões humanas">
</picture>

</details>

## O que ele faz

- **Mantém os agentes em execução.** Gerencie sessões (unidades) no tmux em macOS e Linux, localmente ou por ssh. Sem relay, conta Airship ou daemon do Airship.
- **Oferece chat nativo.** Leia conversas, confira diffs de ferramentas e responda a aprovações no próprio chat. O terminal fica a um clique. Explore arquivos locais e arraste-os para o chat; uploads remotos passam pela CLI.
- **Reúne o que precisa de você.** Uma caixa de entrada para decisões humanas, diálogos de permissão e falhas. Agentes recomendam, pessoas respondem e as respostas chegam sem alterações.
- **Distribui o trabalho entre máquinas.** Aloque unidades conforme a capacidade, use worktrees do Git e mova espaços de trabalho, sessões e decisões entre hosts com verificações prévias, validação do destino e reversão quando for seguro.
- **Controla contexto e fluxo de trabalho.** Renove o contexto do Claude com uma passagem de contexto salva e compacte o Codex em um limite configurado. Use o framework incluído ou traga o seu.
- **Facilita o uso do teclado.** Menus, dicas e a paleta de comandos mostram atalhos por todo o app. Pressione ⌘/ para abrir a referência com busca.

## Instalação

### CLI

Each host needs a native Airship release and **tmux 3.2+**, plus an installed, authenticated Claude Code and/or Codex CLI. Remote hosts need noninteractive ssh key authentication; connection settings stay in your ssh config. A local-only setup needs no ssh. Git is required for worktrees and Git workspace moves; the default framework's GitHub lanes also need authenticated `gh`. The CLI is built from the root Rust workspace and needs no Python interpreter.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

The installer verifies `SHA256SUMS`, installs the matching native executable, then initializes Airship, including the periodic tick and tmux service. Add the PATH line to your shell startup file; the installer does not edit it.

Para conferir a configuração antes:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Use `init --no-scheduler` para gerenciar os ticks por conta própria. Um `init` posterior preserva essa escolha; `init --scheduler` reativa o agendamento. A configuração registra integrações em `~/.airship/install.json`. `uninstall --keep-data` remove integrações registradas e não modificadas, e se recusa a remover unidades em execução sem solicitação explícita. Veja [configuração e desinstalação](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

For offline release files, put the platform executable and `SHA256SUMS` together and use `install.sh --from` with that directory, or supply an HTTPS release base URL. From source:

```sh
make release-artifacts PLATFORM=macos-arm64
sh dist/install.sh --from dist
```

Build the CLI directly with `cargo build --release -p airship`; the executable is `target/release/airship`. Native release platforms are `macos-arm64`, `macos-x86_64`, `macos-universal`, `linux-x86_64` and `linux-aarch64`.

### App para Mac

Requer **macOS 15+**. Baixe `Airship-<version>.dmg` em [GitHub Releases](https://github.com/lorenjphillips/airship/releases/latest), arraste o Airship para Applications, abra a cópia instalada e escolha **Install and set up**. O app inclui a CLI correspondente, verifica Airship CLI e tmux e orienta sobre dependências ausentes. Escolha System, Light ou Dark em Settings → Appearance.

Para Homebrew, baixe o cask do release e instale o arquivo local:

```sh
curl -fsSL https://github.com/lorenjphillips/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

Veja o [uso de casks locais](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). O DMG e o cask dependem de um release assinado publicado; artefatos de CI sem assinatura são para desenvolvimento. Compilar do código-fonte exige Swift 6 e o SDK do macOS; os testes do app e releases universais exigem o Xcode completo:

```sh
make release-artifacts PLATFORM=macos-universal
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Builds do código-fonte usam assinatura ad-hoc por padrão. Veja o [guia do app](../../app/AGENTS.md), o [sistema de design](../../docs/design/system.md) e o [ambiente de prévias sintéticas](../../app/Preview/README.md). Todas as capturas acima usam dados sintéticos.

## Primeiros passos em cinco minutos

Experimente o fluxo sem credenciais nem CLI de agente. O tour cria unidades e arquivos temporários, demonstra decisões e a entrega literal das respostas e depois limpa tudo:

```sh
airship tour --runtime stub
```

Para trabalho real, autentique seu runtime e execute de dentro de um repositório:

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Use `--runtime codex` para o Codex. Adicione uma máquina por um alias ssh existente (substitua `worker-ssh`):

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` implanta o Airship; a instalação e o login do runtime continuam por sua conta. Verifique com `airship move check helper --to box-a` e mova com `airship move helper --to box-a`. `airship evacuate box-a --dry-run` mostra o plano de evacuação, excluindo orquestradores salvo quando solicitados. Veja [movimentação e recuperação](../../docs/spec/moves.md).

## Permissões

Todo host começa em **Asks first (perguntar antes)** (`ask`). Claude usa `acceptEdits`: edições comuns podem prosseguir, enquanto comandos fora das permissões autorizadas pedem aprovação. Codex usa sandbox workspace-write e aprovações sob demanda. Os diálogos pausam o trabalho e aparecem como pendentes da sua atenção; lanes não interativas registram ações negadas nos resultados em vez de esperar uma resposta.

**Full Access (sem supervisão)** remove aprovações e o sandbox do runtime. As ferramentas têm o acesso do seu usuário, incluindo credenciais e serviços de rede. É uma escolha por host; a proteção que reserva respostas a humanos não é um sandbox de segurança. Confira antes de ativar:

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

As mudanças valem após reiniciar: `--apply idle` espera o próximo ponto disponível na mesma conversa; `--apply now` interrompe o turno atual. Sem `--apply`, ampliar permissões espera o próximo reinício. Confira o selo da unidade até ela reiniciar. Sessões adotadas no lugar são ignoradas; hosts inacessíveis mantêm a última política e aparecem como desatualizados. Movimentações usam a política do destino. **Auto-review (revisão automática)** (`auto`) usa a revisão de aprovações do runtime quando disponível e recorre a `ask` caso contrário. O painel Permissions do host no app mostra os mesmos controles e impactos. Veja os [modos de permissão](../../docs/spec/config.md#6-permission-modes-and-full-access).

## Frameworks

O framework `default` incluído fornece instruções de orquestração, lanes build/review/resolve/gate, níveis, executores, textos de renovação de contexto e verificações de tick. Consulte-o com `airship role ls` e `airship framework describe`. Um orquestrador coordena o trabalho; uma lane executa uma tarefa delimitada; um agente é uma sessão geral. Orquestradores têm a renovação de contexto ativada; lanes não podem pedir decisões. Tick cuida de saúde, entrega, reinícios e verificações do framework; `tick --fast` executa as verificações frequentes.

Estenda blocos com `framework new`, gere uma cópia independente completa com `framework eject` ou selecione um diretório com `framework use`. `airship framework use none` mantém sessões, decisões, renovação de contexto e movimentações. Execute lanes de comandos simples com `airship lane run checks -- make test`. Veja o [exemplo de framework](../../docs/framework-example.md).

## Controle por agentes e scripts

`airship guide` adapta as instruções ao chamador e à configuração. `airship commands --json` expõe comandos, flags, schemas e metadados `agent_safe`. Use a verificação de prontidão em vez de digitar diretamente no tmux:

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

Defina `decision_id` com o id retornado. Agentes nunca devem responder decisões nem inventar mensagens do operador. Pessoas respondem no app ou em um shell externo com `airship answer <decision-id> --accept --operator`.

JSON usa um envelope `airship/v1`: `ok`, `data`, `warnings` e, em falhas, um `error` com `kind`, `code`, `message`, `hint`. Streams emitem eventos antes do envelope final; o monitoramento de status continua até ser interrompido. Nenhum comando solicita entrada interativa, exceto `attach`. A saída 0 indica sucesso; 1–4 abrangem erros internos, de uso, capacidade e item não encontrado; 5–9, indisponibilidade, recusa, inacessibilidade, resultado parcial e ambiguidade; 10–13, recuperação ou progresso de movimentações; 14, erros de framework. Trate `error.code` e as orientações; nunca repita gravações às cegas. Veja o [protocolo de comunicação](../../docs/protocol.md) e a [referência da CLI](../../docs/cli.md).

## Modelos e contexto

Cada runtime escolhe seu modelo por padrão. Descubra ids pelas CLIs instaladas:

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

Substitua `<model>` pela sua escolha. Use `--host box-a` para padrões do host ou `start --model` / `--effort` / `--ctx-limit` para uma unidade. `models ctx` controla o limite de renovação/compactação, não a janela máxima. Se a janela não puder ser detectada, configure `models.<runtime>.windows` com um mapa JSON de ids para quantidades de tokens. Padrões afetam futuras inicializações; `airship set` altera uma unidade existente. Veja a [resolução de modelo e contexto](../../docs/spec/config.md#7-models-and-context).

## Documentação e contribuições

- [Referência da CLI](../../docs/cli.md) · [Protocolo JSON](../../docs/protocol.md)
- [Arquitetura](../../docs/spec/00-architecture.md) · [configuração](../../docs/spec/config.md) · [runtimes](../../docs/spec/runtimes.md)
- [Exemplo de framework](../../docs/framework-example.md) · [movimentações](../../docs/spec/moves.md) · [app para Mac](../../docs/spec/app.md) · [testes](../../docs/spec/testing.md)
- [Como contribuir](../../CONTRIBUTING.md) · [instruções para agentes](../../AGENTS.md) · [traduções](../../docs/i18n/CONTRIBUTING.md)
- [Publicação de releases](../../docs/releasing.md) · [relatos privados de vulnerabilidades](../../SECURITY.md)

Run `make test`, `make lint-boundary`, `make scrub`, `make e2e` and `make release-artifacts`; app changes also need `swift build` and `swift test` from `app/`. Tests isolate homes, runtimes and tmux sockets. Native containment and acceptance checks live in `xtask/`; executable tests require isolated fixture homes and inherited containment.

## Licença

[MIT](../../LICENSE). Veja os [avisos de terceiros](../../THIRD_PARTY_NOTICES.md) para as licenças das dependências do terminal. Criado pela Marker.
