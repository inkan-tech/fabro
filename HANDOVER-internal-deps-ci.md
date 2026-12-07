# Handover : CI "Internal dependencies" (inkan-tech/fabro) pour Mac M1

Date : 2026-12-07. Doc de référence (Claude Docs) : "Fabro : passation CI",
https://claude.ai/artifact/YQ4ZrRc9mqiz9RJWQgocz6

## État en une phrase

Le workflow `Internal dependencies` tourne sur `inkan-runner-amd64` et repasse au vert le 2026-12-07
(run 47791351242) après la PR #16. Il ne peut toujours pas ouvrir sa PR de mise à jour (403, voir « Reste à faire »).

## Règle d'or avec `gh`

Toujours `-R inkan-tech/fabro`. Sans `-R`, `gh` lit le dépôt amont `fabro-sh/fabro`.
Ses échecs (ex. run 45863623818) ne sont pas ceux de notre dépôt.

```bash
gh run list -R inkan-tech/fabro --workflow internal-deps.yml --limit 5
gh workflow run internal-deps.yml -R inkan-tech/fabro
gh run view <id> -R inkan-tech/fabro
```

## Ce qui est fait (PR fusionnées dans inkan-tech/fabro)

| PR | Effet |
|----|-------|
| #3 | `internal-deps.yml` : `runs-on: inkan-runner-amd64` |
| #5 | `rust.yml`, `nightly.yml`, `typescript.yml` sur `ubuntu-24.04` (hébergé GitHub). Rien à décider. |
| #7 | Contrôle du pin sandbox-driver + re-pin après `cargo update` |
| #8 | lithos-llm retiré de `INTERNAL_CRATES`, figé à `2e3d3b3ff7f72b121263651f3622e38ee34f47e4` |
| #9 | `Cargo.toml` : 8 deps `sandbox-driver*` en `rev = 0a073809773b0ae007b316973d8c0993ca6a5d21` ; `Cargo.lock` avance Petri, Pebble, twins |
| #16 | Pin sandbox-driver passé au tag v2.1 (`1da4959f6890a1c80adaef5240d333110d5b89f6`), comme Petri #162 et Pebble #55 ; `Cargo.lock` : Petri `0fe02a28`, Pebble `51fb29e1`, twins `86b4e0e1` |

Runs de test : 45631474519 (échec pin, corrigé #7), 45655741738 (échec `long_cache_write`, corrigé #8),
45779403479 (échec E0053, deux copies de sandbox-driver, corrigé #9), 45807357463 (succès 33 s),
45893162650 (succès 23 s, 2026-11-26), 47618084854 et 47765615739 (échec pin : Petri et Pebble passés à v2.1, corrigé #16),
47791351242 (succès, 2026-12-07, étape Test sautée : aucun commit amont n'a bougé).

## Fait le 2026-12-06 (depuis le Mac)

- **Alerte Grafana "GitHub run queued too long"** (règle `eg42mkopjggsgc`) : état Normal, santé `ok`,
  dernière évaluation 2026-12-06 18:38 UTC. Instance `repo=fabro` en « Normal (NoData) » : aucun run
  en attente. Lue avec le MCP grafana (compte de service `claude-mcp`). Doc mis à jour : case
  « Alerte revenue à Normal » cochée, ligne du tableau renseignée.
- Doc : paragraphe isolé « Run 45631474519 » supprimé.

## Échecs du 2026-12-01 au 2026-12-07

- **2026-12-01 à 2026-12-05 : création de PR refusée.** L'étape Test passe, la branche `bot/internal-deps`
  est poussée, puis `gh pr create` répond `GitHub Actions is not permitted to create or approve pull requests (HTTP 403)`.
- **2026-12-06 et 2026-12-07 : pin sandbox-driver.** Petri et Pebble sont passés au tag v2.1 le 2026-12-05 ; le lock avait
  deux copies. Corrigé par la PR #16. Le message `::error::` n'affiche que le premier rev (il s'arrête au saut de ligne).

## Reste à faire

1. **Ouverture de la PR de mise à jour (403)** : le réglage « Allow GitHub Actions to create and approve pull requests »
   est désactivé pour l'organisation inkan-tech, et l'API refuse de l'activer sur le dépôt
   (`409 The enterprise does not allow GitHub Actions to create or approve pull requests`). Deux voies :
   l'activer dans la politique Actions de l'enterprise puis de l'organisation, ou faire ouvrir la PR par un jeton
   de GitHub App (`actions/create-github-app-token`) au lieu du `GITHUB_TOKEN`.
2. **Vrai test de mise à jour** : les deux derniers runs ont sauté l'étape Test (aucun commit amont n'a bougé).
   Relancer quand un `main` de Petri, Pebble ou twins bouge. Le run complet de 60 min n'est pas prouvé
   sur 1 à 2 CPU.
3. **Gel lithos-llm** : lever quand Petri `main` renseigne `TokenCounts::long_cache_write`
   (ajouté par lithos-llm `f81e649de`). Les PR ouvertes de Petri ne sont pas vérifiées.
4. **Gel sandbox-driver** (tag v2.1, `1da4959`) : lever quand Fabro, Petri et Pebble passent ensemble
   à la nouvelle API (PR Fabro #1124, brouillon).

## Côté Mac M1

- Clé GPG de signature : `52CE344888BF402D` (absente de la machine Linux ; là-bas on a signé avec `6883902C6778CA1D`).
  Commits : `git -c user.signingkey=52CE344888BF402D -c user.email=nicolas.thomas@inkan.link commit -S`,
  `GIT_COMMITTER_EMAIL=nicolas.thomas@inkan.link`. Pas de `Co-Authored-By`. `main` est protégée : PR obligatoire.
- Chaque PR : commentaire listant les issues résolues (« Résout #N » ou « Ne résout aucune issue »).
- Scale sets ARC : `/Users/nicolasthomas/inkan/infra-as-code/gke/k8s/runners-values-amd64.yaml`
  (et `-arm-heavy`, `-rust`, `-web`).
- Runner : `inkan-runner-amd64` = amd64, 1 à 2 CPU. Le Mac M1 est arm64 : ne pas y reproduire les
  builds amd64 sans `--target`.
- Fichier du workflow : `.github/workflows/internal-deps.yml` (variables `INTERNAL_CRATES`, `SANDBOX_DRIVER_PIN`).
