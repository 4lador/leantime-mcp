# Hermes Agent — intégration

[leantime-mcp](../README.md) fonctionne tel quel avec [Hermes Agent](https://hermes-agent.nousresearch.com) (NousResearch) : Hermes consomme les serveurs **MCP stdio arbitraires** (`mcp_servers:` dans `~/.hermes/config.yaml`, même shape que Claude Code). Aucun code côté leantime-mcp — seulement de la configuration.

> **Validé en live** (2026-12-04) : CachyOS · Hermes Agent v0.23.6 (2026.9.24) · leantime-mcp 2.10.2 · Leantime 3.13.2 locale (env explicite) **et instance hébergée réelle (commande nue + keyring)**. Handshake, tools/list (43 outils), listing projets, create → update ticket, bulk create avec `idempotencyKey` (bulk 3 tickets : 5,7 s, largement dans le timeout), re-read direct confirmant la persistance. Le reste de cette page est de la configuration recommandée, pas des résultats mesurés.

## Configuration

**Recommandé — commande nue, zéro credential dans Hermes** : `leantmcp` résout ses creds du keyring au démarrage (voir [Secrets](#secrets--le-keyring-dabord-zéro-credential-dans-hermes)) :

```bash
leantmcp url set https://ton-instance && leantmcp key set lt_…   # une fois
```

```yaml
# ~/.hermes/config.yaml
mcp_servers:
  leantime:
    command: /usr/local/bin/leantmcp
    args: ["serve"]
```

Alternative — la CLI officielle de Hermes (connecte, découvre les 43 outils, écrit la config ; les creds passent alors **en littéral** dans `config.yaml`, voir [Secrets](#secrets--le-keyring-dabord-zéro-credential-dans-hermes)) :

```bash
hermes mcp add leantime --command /chemin/absolu/leantmcp --args serve \
  --env LEANTIME_URL="https://ton-instance" \
  --env LEANTIME_API_KEY="lt_…"
```

Puis `hermes mcp test leantime` (doit répondre exit 0 avec les 43 outils) et `/reload mcp` ou une nouvelle session.

> **Chemin absolu obligatoire** : Hermes spawn le process depuis son propre répertoire de travail.

## Recommandations

| Clé | Valeur conseillée | Pourquoi |
|---|---|---|
| `supports_parallel_tool_calls` | `false` (défaut) | Le rate limit Leantime (10 req/min par défaut) et l'ordre des mutations préfèrent le séquentiel |
| `single_instance` | `true` si les agents tournent **sans** creds en env (keyring partagé) | Sans creds en env, le serveur lit le keyring (`~/.config/leantime/`) et le journal d'idempotence — un seul writer à la fois |
| `timeout` | 300 (défaut) | Un bulk de ~19 appels au rate limit réel estime ~98 s — le défaut suffit ; au-delà de ~30 items, découpe |
| `tools.exclude` | ex. `[*_delete_*]` pour des agents observateurs | Les tools destructifs exigent déjà `confirm`/policy, mais ne pas les montrer du tout est encore plus sûr |
| Profil serveur | `leantmcp tools disable destructive` (persistant) | Équivalent côté serveur du filtre ci-dessus — les deux se combinent |

## Secrets — le keyring d'abord (zéro credential dans Hermes)

Le pattern le plus simple **et** le plus sûr : aucune cred dans la config Hermes. `leantmcp` lit ses credentials du **keyring** (`~/.config/leantime/`) au démarrage — c'est un fichier disque, pas de l'environnement : le filtrage d'env de Hermes (qui ne passe aux serveurs stdio qu'un baseline sûr incluant `HOME`) est sans effet dessus.

```bash
leantmcp url set https://ton-instance   # une fois
leantmcp key set lt_…                   # une fois — stocké en 600 dans le keyring
```

```yaml
mcp_servers:
  leantime:
    command: /usr/local/bin/leantmcp
    args: ["serve"]
```

> **Validé en live** : `hermes mcp test leantime` exit 0 en commande nue, creds résolues du keyring vers l'instance hébergée — zéro secret dans `config.yaml`.

### Alternatives (multi-instances / sans keyring)

1. **Refs** : `LEANTIME_API_KEY: "${env:LEANTIME_API_KEY}"` dans l'entrée + la valeur dans `~/.hermes/.env` — utile par profil Hermes (`hermes -p <name>`) pour pointer sur des instances différentes sans keyring.
2. **Littéral** dans le bloc `env:` (ce que `hermes mcp add --env` écrit) : fonctionne, acceptable pour du jetable local — mais la clé vit alors dans `config.yaml` ; à éviter si ce fichier est synchronisé ou versionné.

> ⚠️ Ne confonde pas : le keyring est résolu par le process `leantmcp` lui-même (fichier disque), alors que les variables `LEANTIME_URL`/`LEANTIME_API_KEY` sont de l'environnement — seul ce second canal est filtré par Hermes.

## Instances multiples

Un profil Hermes (`hermes -p <name>`) a son propre `HERMES_HOME` : une entrée `mcp_servers.leantime` par profile pointant vers des instances différentes fonctionne sans collision. Dans le même profil, plusieurs serveurs leantime vers des instances différentes : nomme-les (`leantime-prod`, `leantime-local`) — chaque serveur génère un toolset `mcp-<name>` filtrable via `--toolsets`.

## Rate limit & gros volumes

- Défaut Leantime : **10 req/min** — le serveur retraille automatiquement les 429 avec backoff adaptatif et émet des `notifications/progress` (MCP standard, affichés par Hermes).
- Bulk : découpe par **≤ 10 items** et passe toujours un `idempotencyKey` (rejouable sans doublon). Le tool avertit lui-même quand la durée estimée dépasse un timeout client typique.
- Un one-shot Hermes qui enchaîne ~10 calls passe dans la fenêtre de burst ; les campagnes plus longues s'étalent sur plusieurs minutes — c'est normal.

## Vérifier l'installation

```bash
hermes mcp test leantime          # exit 0 + les 43 outils
hermes chat -q "Liste mes projets Leantime" --oneshot
```
