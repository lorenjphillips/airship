<!-- Translated from README.md; source-blob: 3bac556f24d57d3ad4eb44430631efc938d4da75 -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../brand/lockup-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="../../brand/lockup.svg">
  <img src="../../brand/lockup.svg" alt="airship" width="280">
</picture>

Exécutez des agents Claude Code et Codex sur vos propres machines, depuis une CLI et une app Mac native.

[English](https://github.com/marker-ai/airship/blob/main/README.md) · [简体中文](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.zh-CN.md) · [繁體中文](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.zh-TW.md) · [日本語](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.ja.md) · [한국어](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.ko.md) · [Español](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.es.md) · [Português](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.pt-BR.md) · [Deutsch](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.de.md) · **[Français](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.fr.md)** · [Русский](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.ru.md) · [Tiếng Việt](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.vi.md) · [Türkçe](https://github.com/marker-ai/airship/blob/main/docs/i18n/README.tr.md)

![Chat sombre avec un diff d’outil et des agents sur plusieurs hôtes](../../docs/images/readme-chat-dark.png)

![Chat clair avec Explorer et des références de fichiers dans la zone de saisie](../../docs/images/readme-explorer-light.png)

<details>
<summary>Approbations dans le chat et boîte de réception de la flotte</summary>

![Chat en pause sur une carte d’approbation aux choix numérotés](../../docs/images/readme-approval-dark.png)

![Fenêtre principale avec plusieurs hôtes, unités et décisions humaines](../../docs/images/readme-hosts-dark.png)

</details>

## Fonctionnalités

- **Gardez vos agents en activité.** Gérez des sessions (unités) dans tmux sur macOS et Linux, en local ou par ssh. Sans relais, compte Airship ni démon Airship.
- **Travaillez dans un chat natif.** Lisez les échanges, examinez les diffs des outils et répondez aux demandes d’approbation dans la conversation. Le terminal reste à un clic. Parcourez les fichiers locaux et glissez-les dans le chat ; les transferts distants passent par la CLI.
- **Repérez ce qui vous attend.** Une boîte de réception rassemble décisions humaines, demandes de permissions et erreurs. Les agents recommandent, les humains répondent, les réponses sont transmises mot pour mot.
- **Répartissez le travail entre machines.** Placez les unités selon la capacité, utilisez les worktrees Git et déplacez espaces de travail, sessions et décisions entre hôtes, avec contrôles préalables, vérification de la destination et retour arrière lorsque c’est sûr.
- **Maîtrisez contexte et méthode.** Renouvelez le contexte de Claude grâce à une passation sauvegardée ; compactez celui de Codex à un seuil configuré. Utilisez le framework fourni ou le vôtre.
- **Pilotez au clavier.** Menus, infobulles et palette de commandes affichent les raccourcis dans toute l’app Mac. ⌘/ ouvre leur référence avec recherche.

## Installation

### CLI

Chaque hôte nécessite **Python 3.12+** et **tmux 3.2+**, ainsi que Claude Code et/ou Codex CLI installés et authentifiés. Les hôtes distants nécessitent une authentification ssh par clé sans interaction ; la connexion reste définie dans votre configuration ssh. Une installation purement locale ne nécessite pas ssh. Git est requis pour les worktrees et les déplacements d’espaces de travail Git ; les lanes GitHub du framework par défaut nécessitent aussi `gh` authentifié. La CLI utilise uniquement la bibliothèque standard Python.

```sh
curl -fsSL https://airship.party/install.sh | sh
export PATH="$HOME/.airship/bin:$PATH"
```

L’installateur vérifie `SHA256SUMS`, installe le zipapp et un lanceur lié à votre interpréteur Python, puis initialise Airship, y compris le tick périodique et le service tmux. Ajoutez la ligne PATH au fichier de démarrage de votre shell ; l’installateur ne le modifie pas.

Pour examiner la configuration avant de l’appliquer :

```sh
curl -fsSL https://airship.party/install.sh | sh -s -- --no-init
airship init --dry-run
airship init
```

Utilisez `init --no-scheduler` pour gérer les ticks vous-même. Les prochains `init` conservent ce choix ; `init --scheduler` réactive la planification. Les intégrations sont enregistrées dans `~/.airship/install.json`. `uninstall --keep-data` supprime les intégrations enregistrées non modifiées et refuse de supprimer les unités en cours sans demande explicite. Voir [configuration et désinstallation](../../docs/spec/config.md#8-files-outside-airship_home-and-uninstall).

Pour une installation hors ligne, placez `airship.pyz` et `SHA256SUMS` dans le même répertoire et passez celui-ci à `install.sh --from`, ou fournissez une URL de base HTTPS de release. Depuis les sources :

```sh
make release-artifacts PYTHON=python3.12
sh dist/install.sh --from dist --python python3.12
```

Vous pouvez aussi remplacer `airship` par `python3.12 dist/airship.pyz` dans les exemples.

### App Mac

Nécessite **macOS 15+**. Téléchargez `Airship-<version>.dmg` depuis [GitHub Releases](https://github.com/marker-ai/airship/releases/latest), glissez Airship dans Applications, ouvrez la copie installée et choisissez **Install and set up**. L’app inclut la CLI correspondante, vérifie Python et tmux et explique les dépendances manquantes. Choisissez System, Light ou Dark dans Settings → Appearance.

Avec Homebrew, téléchargez le cask de la release et installez le fichier local :

```sh
curl -fsSL https://github.com/marker-ai/airship/releases/latest/download/airship.rb -o airship.rb
brew install --cask ./airship.rb
```

Voir l’[utilisation des casks locaux](https://github.com/Homebrew/homebrew-cask/blob/main/USAGE.md). Le DMG et le cask nécessitent une release signée publiée ; les artefacts CI non signés servent au développement. Compiler les sources nécessite Swift 6 et le SDK macOS ; les tests de l’app et les releases universelles nécessitent Xcode complet :

```sh
make release-artifacts PYTHON=python3.12
app_dest=$(mktemp -d)
AIRSHIP_APP_DEST="$app_dest" app/build.sh --no-open
open "$app_dest/Airship.app"
```

Les compilations depuis les sources utilisent par défaut une signature ad-hoc. Voir le [guide de l’app](../../app/AGENTS.md), le [système de design](../../docs/design/system.md) et le [banc de prévisualisation synthétique](../../app/Preview/README.md). Toutes les captures ci-dessus utilisent des données synthétiques.

## Démarrage en cinq minutes

Essayez le parcours sans identifiants ni CLI d’agent. La visite crée des unités et fichiers temporaires, montre les décisions et la transmission exacte des réponses, puis nettoie tout :

```sh
airship tour --runtime stub
```

Pour travailler réellement, authentifiez votre runtime puis exécutez depuis un dépôt :

```sh
airship start helper --runtime claude --cwd "$PWD" --prompt "Explain this repository"
airship status
airship attach helper
# Detach with Ctrl-b, then d; the agent keeps running.
airship send helper --text "List the next three useful improvements" --queue
```

Utilisez `--runtime codex` pour Codex. Ajoutez une machine avec un alias ssh existant (remplacez `worker-ssh`) :

```sh
airship host add box-a --ssh worker-ssh
airship doctor --mesh
airship start remote-helper --runtime codex --host box-a --cwd /path/to/repo
airship status --host all
```

`host add` déploie Airship ; l’installation et la connexion au runtime restent à votre charge. Vérifiez avec `airship move check helper --to box-a`, puis déplacez avec `airship move helper --to box-a`. `airship evacuate box-a --dry-run` affiche le plan d’évacuation en excluant les orchestrateurs, sauf demande explicite. Voir [déplacements et récupération](../../docs/spec/moves.md).

## Permissions

Chaque hôte démarre en **Asks first (demander d’abord)** (`ask`). Claude utilise `acceptEdits` : les modifications courantes peuvent avancer, tandis que les commandes hors permissions autorisées demandent une approbation. Codex utilise un bac à sable workspace-write avec approbations à la demande. Les dialogues suspendent le travail et signalent qu’ils vous attendent ; les lanes non interactives consignent les actions refusées dans leurs résultats au lieu d’attendre une saisie.

**Full Access (sans surveillance)** supprime les approbations et le bac à sable du runtime. Les outils disposent des accès de votre utilisateur, y compris aux identifiants et services réseau. Ce choix est propre à chaque hôte ; la protection réservant les réponses aux humains n’est pas un bac à sable de sécurité. Examinez le changement avant activation :

```sh
airship host set box-a --permissions unattended --dry-run
airship host set box-a --unattended on --confirm "unattended box-a" --apply idle
# Return to asks-first; affected units restart when next ready.
airship host set box-a --unattended off --apply idle
airship host permissions
```

Les changements prennent effet au redémarrage : `--apply idle` attend le prochain état prêt dans la même conversation ; `--apply now` interrompt le tour actuel. Sans `--apply`, un assouplissement attend le prochain redémarrage. Vérifiez le badge de l’unité jusque-là. Les sessions adoptées sur place sont ignorées ; les hôtes injoignables conservent leur dernière politique et sont indiqués comme obsolètes. Les déplacements utilisent la politique de destination. **Auto-review (examen automatique)** (`auto`) utilise l’examen des approbations du runtime s’il est pris en charge, sinon revient à `ask`. Le panneau Permissions de l’hôte dans l’app présente les mêmes réglages et leur impact. Voir les [modes de permissions](../../docs/spec/config.md#6-permission-modes-and-full-access).

## Frameworks

Le framework `default` fourni apporte des instructions d’orchestration, des lanes build/review/resolve/gate, des niveaux, des exécuteurs, des textes de renouvellement de contexte et des contrôles tick. Consultez-le avec `airship role ls` et `airship framework describe`. Un orchestrateur coordonne le travail ; une lane exécute une tâche délimitée ; un agent est une session générale. Le renouvellement est activé pour les orchestrateurs ; les lanes ne peuvent pas demander de décisions. Tick gère l’état de santé, la transmission, les redémarrages et les contrôles du framework ; `tick --fast` lance les contrôles fréquents.

Étendez des blocs avec `framework new`, créez une copie autonome complète avec `framework eject` ou sélectionnez un répertoire avec `framework use`. `airship framework use none` conserve sessions, décisions, renouvellement et déplacements. Lancez des lanes de commandes simples avec `airship lane run checks -- make test`. Voir l’[exemple de framework](../../docs/framework-example.md).

## Pilotage depuis des agents et scripts

`airship guide` adapte les instructions à l’appelant et à la configuration. `airship commands --json` expose commandes, options, schémas et métadonnées `agent_safe`. Utilisez le contrôle de disponibilité plutôt que de saisir directement dans tmux :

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

Affectez à `decision_id` l’id retourné. Les agents ne doivent jamais répondre aux décisions ni inventer de messages de l’opérateur. Les humains répondent dans l’app ou depuis un shell externe avec `airship answer <decision-id> --accept --operator`.

JSON utilise une enveloppe `airship/v1` : `ok`, `data`, `warnings` et, en cas d’échec, un `error` contenant `kind`, `code`, `message`, `hint`. Les flux émettent des événements avant l’enveloppe finale ; la surveillance d’état continue jusqu’à son arrêt. Aucune commande ne demande de saisie interactive, sauf `attach`. Le code de sortie 0 signifie réussite ; 1–4 couvrent les erreurs internes, d’usage, de capacité et d’élément introuvable ; 5–9, indisponibilité, refus, hôte injoignable, résultat partiel et ambiguïté ; 10–13, récupération ou progression d’un déplacement ; 14, erreurs de framework. Traitez `error.code` et les indications ; ne relancez jamais une écriture aveuglément. Voir le [protocole de communication](../../docs/protocol.md) et la [référence CLI](../../docs/cli.md).

## Modèles et contexte

Chaque runtime choisit son modèle par défaut. Découvrez les ids depuis les CLI installées :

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

Remplacez `<model>` par votre choix. Utilisez `--host box-a` pour les valeurs par défaut d’un hôte, ou `start --model` / `--effort` / `--ctx-limit` pour une unité. `models ctx` contrôle le seuil de renouvellement ou de compactage, pas la fenêtre maximale. Si la fenêtre ne peut pas être détectée, configurez `models.<runtime>.windows` avec une table JSON associant ids et nombres de tokens. Les valeurs par défaut affectent les lancements futurs ; `airship set` modifie une unité existante. Voir la [résolution du modèle et du contexte](../../docs/spec/config.md#7-models-and-context).

## Documentation et contributions

- [Référence CLI](../../docs/cli.md) · [Protocole JSON](../../docs/protocol.md)
- [Architecture](../../docs/spec/00-architecture.md) · [configuration](../../docs/spec/config.md) · [runtimes](../../docs/spec/runtimes.md)
- [Exemple de framework](../../docs/framework-example.md) · [déplacements](../../docs/spec/moves.md) · [app Mac](../../docs/spec/app.md) · [tests](../../docs/spec/testing.md)
- [Contribuer](../../CONTRIBUTING.md) · [instructions pour les agents](../../AGENTS.md) · [traductions](../../docs/i18n/CONTRIBUTING.md)
- [Publication](../../docs/releasing.md) · [signalements confidentiels de vulnérabilités](../../SECURITY.md)

Exécutez `make test`, `make lint-boundary`, `make scrub`, `make e2e` et `make zipapp` ; les modifications de l’app nécessitent aussi `swift build` et `swift test` depuis `app/`. Les tests isolent les répertoires personnels, runtimes et sockets tmux. Les artefacts E2E sont dans `tests/e2e/out/`, et `latest` pointe vers l’exécution la plus récente.

## Licence

[MIT](../../LICENSE). Voir les [mentions tierces](../../THIRD_PARTY_NOTICES.md) pour les licences des dépendances du terminal. Créé par Marker.
