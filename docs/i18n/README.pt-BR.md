<!-- Translated from README.md; source-blob: 3bac556f24d57d3ad4eb44430631efc938d4da75 -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="../../brand/lockup.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Execute agentes do Claude Code e do Codex nas suas próprias máquinas, com uma CLI e um app nativo para Mac.

[English](https://github.com/marker-ai/airship/blob/main/README.md) · [简体中文](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.zh-CN.md) · [繁體中文](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.zh-TW.md) · [日本語](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.ja.md) · [한국어](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.ko.md) · [Español](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.es.md) · **[Português](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.pt-BR.md)** · [Deutsch](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.de.md) · [Français](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.fr.md) · [Русский](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.ru.md) · [Tiếng Việt](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.vi.md) · [Türkçe](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.tr.md)

![Chat escuro com diff de ferramenta e agentes em vários hosts](../../docs/images/readme-chat-dark.png)

![Chat claro com Explorer e referências a arquivos no campo de mensagem](../../docs/images/readme-explorer-light.png)

<details>
<summary>Aprovações no chat e caixa de entrada da frota</summary>

![Chat pausado em um cartão de aprovação com opções numeradas](../../docs/images/readme-approval-dark.png)

![Janela principal com vários hosts, unidades e decisões humanas](../../docs/images/readme-hosts-dark.png)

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

Cada host precisa de **Python 3.12+** e **tmux 3.2+**, além do Claude Code e/ou Codex CLI instalados e autenticados. Hosts remotos precisam de autenticação ssh por chave sem interação; os detalhes ficam na sua configuração ssh. Um ambiente apenas local não precisa de ssh. Git é necessário para worktrees e movimentação de espaços de trabalho Git; as lanes de GitHub do framework padrão também precisam de `gh` autenticado. A CLI usa somente a biblioteca padrão do Python.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

O instalador verifica `SHA256SUMS`, instala o zipapp e um wrapper vinculado ao seu interpretador Python e inicializa o Airship, incluindo o tick periódico e o serviço do tmux. Adicione a linha PATH ao arquivo de inicialização do shell; o instalador não o altera.

Para conferir a configuração antes:

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Use `init --no-scheduler` para gerenciar os ticks por conta própria. Um `init` posterior preserva essa escolha; `init --scheduler` reativa o agendamento. A configuração registra integrações em `~/.airship/install.json`. `uninstall --keep-data` remove integrações registradas e não modificadas, e se recusa a remover unidades em execução sem solicitação explícita. Veja [configuração e desinstalação](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

Para arquivos de release offline, coloque `airship.pyz` e `SHA256SUMS` juntos e passe o diretório a `install.sh --from`, ou forneça uma URL base HTTPS de release. A partir do código-fonte:

```sh
make release-artifacts PYTHON=python3.12
sh dist/install.sh --from dist --python python3.12
```

Você também pode substituir `airship` por `python3.12 dist/airship.pyz` nos exemplos.

### App para Mac

Requer **macOS 15+**. Baixe `Airship-<version>.dmg` em [GitHub Releases](https://github.com/marker-ai/airship/releases/latest), arraste o Airship para Applications, abra a cópia instalada e escolha **Install and set up**. O app inclui a CLI correspondente, verifica Python e tmux e orienta sobre dependências ausentes. Escolha System, Light ou Dark em Settings → Appearance.

Para Homebrew, baixe o cask do release e instale o arquivo local:

```sh
curl -fsSL https://github.com/marker-ai/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

Veja o [uso de casks locais](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). O DMG e o cask dependem de um release assinado publicado; artefatos de CI sem assinatura são para desenvolvimento. Compilar do código-fonte exige Swift 6 e o SDK do macOS; os testes do app e releases universais exigem o Xcode completo:

```sh
make release-artifacts PYTHON=python3.12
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

Execute `make test`, `make lint-boundary`, `make scrub`, `make e2e` e `make zipapp`; mudanças no app também exigem `swift build` e `swift test` em `app/`. Os testes isolam diretórios pessoais, runtimes e sockets do tmux. Os artefatos E2E ficam em `tests/e2e/out/`, com `latest` apontando para a execução mais recente.

## Licença

[MIT](../../LICENSE). Veja os [avisos de terceiros](../../THIRD_PARTY_NOTICES.md) para as licenças das dependências do terminal. Criado pela Marker.
