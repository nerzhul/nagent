# Plan — Session de dev autonome : suivre en direct sans saturer le contexte

## 0. Principe directeur

Le but de nagent est d'être un **agent de dev autonome** que l'on
**suit en direct dans le chat**, comme avec KiloCode ou Mistral Vibe :
chaque lecture, chaque commande, chaque test apparaît en streaming dans
la conversation, et l'humain intervient (approbation, question) au fil
de l'eau. Les runs headless (`async_mode`, scheduler) restent réservés
aux tâches de fond, pas à la session de dev interactive.

Conséquence : on ne sacrifie pas la visibilité pour le contexte. On
sépare deux couches :

- **Le transcript** (complet, persisté côté serveur, affiché en UI) :
  tout ce que l'agent a fait, vu par l'humain.
- **Le prompt** (compacté, envoyé au modèle) : un résumé des vieux
  tours + les sorties d'outils réduites à l'essentiel.

**Strata est un donné : on ne modifie rien côté harness.** Il sert des
modèles locaux à fenêtre finie (32K–128K), ne tronque jamais les
requêtes, et fait déjà sa propre compaction automatique. Tous les
leviers actionnables de ce plan sont côté **nagent** (le produit) ou
côté **hygiène de session** :

- **nagent** : son tool loop a déjà `auto_compact`, `shrink_history`,
  `messages_to_summarize`, des événements SSE `context_usage` /
  `context_exceeded`, des caps sur les sorties d'outils, et persiste
  les messages côté serveur. C'est là que porte le plan de changements
  code (§6).

## 1. Constat

> `400 invalid request: request exceeds the context window: prompt (136364 tokens) leaves no room to answer in the context (131072); requests are never truncated`

Fenêtre de 131 072 tokens (modèle local servi par Strata), requête jamais
tronquée : la session est bloquée. Le contexte se remplit par accumulation
: historique complet des tours, sorties d'outils verbeuses, règles projet.

## 2. Axes

### A. Harnais (Strata) — subi, non modifié

Strata sert le modèle local et ne tronque jamais : si le prompt dépasse
la fenêtre, la session bloque. On ne change aucune config côté Strata ;
les contre-mesures sont toutes côté nagent (axe B) :

- [ ] Tirer parti de la compaction automatique que le tool loop de
  nagent fait déjà (`auto_compact`), abaissée à un seuil plus bas (§6.1).
- [ ] Une session neuve par objectif ; ne pas tirer une session jusqu'à
  l'erreur 400.

### B. Produit (nagent) — transcript complet, prompt compact

- [ ] **Découpler affichage et prompt** : l'UI montre le flux complet
  (messages persistés côté serveur), le modèle reçoit le transcript
  compacté. L'humain suit tout ; le modèle ne paie que le résumé.
- [ ] Laisser `auto_compact` / `shrink_history` du tool loop faire leur
  travail ; ne pas désactiver la compaction pour « garder le contrôle ».
- [ ] Sorties d'outils : **visibles en streaming dans l'UI**, mais
  réduites dans le prompt à un résumé + pointeur vers l'artifact
  persisté (`run_artifacts` / `run_events`) — jamais le brut.
- [ ] Chaque unité de travail produit un **commit** dans le worktree :
  checkpoint consultable par `git log` + diff, la reprise ne dépend pas
  de l'historique de chat.
- [ ] Utiliser la mémoire structurée existante (`memories`, `skills`,
  `tasks.params`) plutôt que de re-expliquer le projet dans le prompt.
- [ ] Fork de session (plan C5) pour repartir d'un état propre quand une
  branche de la conversation a dévié.

### C. Hygiène de session (règles agent)

- [ ] Lire par **plages de lignes ciblées** ; `grep`/recherche de symboles
  avant toute lecture de gros fichier.
- [ ] Ne jamais charger : lockfiles, fichiers générés, bundles, logs
  bruts, snapshots volumineux.
- [ ] `git diff --stat` d'abord ; sorties de tests tronquées (`| tail`).
- [ ] Ne pas relire un fichier déjà vu dans la session.

### D. Mémoire fichier externe (bootstrap de session)

- [ ] `.kilo/memory.md` (< 200 lignes) + les plans de `.kilo/plans/` :
  une nouvelle session démarre avec ce fichier + la consigne, pas avec
  une re-découverte du projet.

### E. Mesure et garde-fous

- [ ] Consommer l'événement SSE `context_usage` (déjà émis par le tool
  loop) pour afficher la conso par tour dans l'UI.
- [ ] Alerte à ~80 % de la fenêtre, action : compaction manuelle côté
  nagent (§6.4) ou nouvelle session. Objectif : régime stable < 60k
  tokens, pics < 90k.

## 3. Propositions audacieuses

1. **Transcript complet, prompt compact** : la conversation affichée
   garde 100 % du flux (comme KiloCode/Vibe), mais le prompt envoyé au
   modèle ne contient qu'un résumé des tours anciens + le tour courant,
   via `auto_compact` côté nagent (§6.1, seuil abaissé).
2. **« Vu en entier, reçu en résumé »** : un log de 50k tokens s'affiche
   en streaming dans le chat, mais le modèle ne reçoit que « N lignes,
   K erreurs (lignes …), complet dans l'artifact … ». Règle pour 100 %
   des outils (§6.2).
3. **Compaction agressive côté nagent** sur les petites fenêtres :
   seuil de compaction proactive abaissé, compaction manuelle
   disponible dans la session **sans la quitter** (§6.1, §6.4).
4. **L'état vit dans le repo, pas dans le prompt** : chaque phase se
   termine par un commit (éventuellement d'un `.nagent/STATE.md`) ;
   une reprise = `git log` + ce fichier + la consigne, jamais le
   transcript.
5. **Sous-agents parallèles** pour l'exploration (lire le code, lancer
   les tests) : le mur d'exploration de l'un n'alourdit pas le contexte
   de la session principale qui écrit.
6. **Session jetable + commit = checkpoint** : chaque unité autonome
   se termine par un état committable ; la session suivante repart du
   commit, pas du transcript.

## 4. Ordre d'application

1. Initialiser `.kilo/memory.md` (D) + adopter les règles de lecture
   économe (C) dans les règles de session.
2. Côté produit (B, §6) : seuil de compaction abaissé, découpler
   transcript affiché / prompt compacté, et généraliser le
   résumé+pointeur des sorties d'outils.
3. Mesurer (E) : conso par tour affichée, alerte à 80 %, objectif < 60k
   stable.

## 5. Critères de succès

- Plus aucune erreur `context window exceeded` sur une session de dev
  interactive type, y compris sur les petites fenêtres de modèles
  locaux servis par le harness.
- Prompt en régime stable < 60k tokens ; pics < 90k tokens.
- L'humain voit 100 % du flux de la boucle de dev en direct dans le
  chat (façon KiloCode/Vibe), pendant que le prompt reste compact.
- Nouvelle session opérationnelle avec seulement `memory.md` + la
  consigne + le dernier commit du worktree.

## 6. Plan détaillé des changements code (nagent)

### 6.0 Ce qui existe déjà (ne pas casser)

| Fichier | Rôle existant |
| --- | --- |
| `crates/nagent-server/src/llm/tool_loop.rs` | Compaction proactive (avant le tour suivant, seuil `auto_compact_threshold_pct`) et réactive (après un 400 `context_length_exceeded`) via `summarize_history` + `compacted_messages` + `shrink_history` (`llm/context_budget.rs`) ; émet `context_usage` / `context_compacted` / `context_exceeded` (`llm/sse.rs`). |
| `crates/nagent-server/src/config/llm.rs` | `auto_compact` (défaut `true`), `auto_compact_threshold_pct` (défaut **95**), `compact_summary_max_tokens` (2048), `context_keep_last_messages` (8), `max_context_retries` (2), `context_usage_in_ui` (true), `model_context_lengths`. Chacun a sa clé TOML + env var. |
| `crates/nagent-server/src/llm/context_window.rs` | `resolve_context_window(model, cfg, http)` : map `model_context_lengths` puis probe upstream. |
| `crates/nagent-server/src/static/chat/stream.js` + `static/chat/context-pill.js` + `index.html` (~l.585) | La pill « ctx 42k / 128k · 33% » existe déjà, avec tons warn ≥ 80 % / critical ≥ 95 %. |
| `chat_messages` (migration `0012`) | Transcript persisté, mais **roles `user`/`assistant`/`system` uniquement** — les tool traces restent en localStorage (commentaire explicite de la migration). |

### 6.1 Changement 1 — seuil de compaction proactive 95 → 70

- `config/llm.rs` : default `auto_compact_threshold_pct` 95 → 70 (clamp `1..=100` inchangé) + tests de clamp existants à mettre à jour.
- `config_file.rs` : résolution env/TOML inchangée (le default seul change).
- Docs : `docs/llm-configuration.md` + `examples/*.toml` (AGENTS.md §5).
- Aucun changement côté harness (Strata) : ce levier est exclusivement
  côté nagent.

### 6.2 Changement 2 — sorties d'outils : SSE complet, prompt « résumé + pointeur » (le cœur)

- Nouveau module `crates/nagent-server/src/llm/tool_output.rs` :
  `llm_visible_tool_content(tool_name, payload, cfg) -> String`.
  Si `payload` dépasse le cap → version réduite pour le modèle :
  nom de l'outil, taille, pour les logs (`local_exec`, `github_get_job_log`, …) nombre de lignes + lignes d'erreur + tail, sinon « N octets tronqués ». Le brut reste dispo via artifact/pointeur.
- Point d'injection : `tool_loop.rs` ~l.1280 — `sse_tool_result_event(&tc.id, &name, ok, &payload)` garde le **payload complet** (UI voit tout), mais le `messages.push({role:"tool", …})` reçoit la version réduite de `tool_output.rs`.
- Config : `[llm].tool_prompt_max_chars` (défaut ~8000, clamp) + env `LLM_TOOL_PROMPT_MAX_CHARS`, et kill-switch `[llm].tool_prompt_summarize` (défaut `true`) + env.
- Tests unitaires du module (résumé de log, seuil, kill-switch) + test du tool loop.

### 6.3 Changement 3 — persister le transcript complet côté serveur (tool traces)

- Migration `0032_chat_tool_events.up/down.sql` : table
  `chat_tool_events(session_id, user_id, ordinal, tool_call_id, name, ok, content_full, content_llm, ts)` — `content_full` = brut affiché à l'humain, jamais renvoyé dans un prompt.
- `tool_loop.rs` : écrire la ligne à chaque `tool_result` (best-effort, bufferisé en fin de tour pour ne pas bloquer le stream).
- Route `GET /v1/chat/session/:sid/messages` : joindre les tool events (ordre `ordinal`) ; la route vérifie déjà le binding `(user, session)`.
- UI : au rechargement d'une session, réafficher les bulles d'outils depuis ces events (`stream.js` / `render.js`), comme en live.

### 6.4 Changement 4 — alerte 80 % avec action

- Serveur : `sse_context_usage_event` (`llm/sse.rs`) gagne `suggest_compact: bool` quand `pct >= [llm].context_warn_pct` (défaut 80, clamp `1..=100`, env `LLM_CONTEXT_WARN_PCT`).
- UI `context-pill.js` : à l'état warn, le title devient « compaction conseillée » et la pill devient cliquable ; le clic déclenche une compaction manuelle (endpoint dédié `POST /v1/chat/session/:sid/compact` qui force `summarize_history` au prochain tour, même sous le seuil).

### 6.5 Changement 5 — fenêtre des modèles locaux sans probe upstream

- Renseigner `[llm].model_context_lengths` (config nagent, doc +
  `examples/*.toml`) pour les modèles servis en local par le harness,
  afin que `resolve_context_window` ne fasse pas de round-trip upstream.

### 6.6 Changement 6 — cap de compactions par tour configurable

- `tool_loop.rs` : `compactions_this_turn < 3` (hardcodé) → `[llm].max_compactions_per_turn` (défaut 3, clamp `1..=10`, env `LLM_MAX_COMPACTIONS_PER_TURN`).

### 6.7 Tests

- Unitaires : `tool_output.rs` (résumé de log, seuil, kill-switch), clamps config, `context_budget.rs` (existant).
- Intégration : tool loop avec un agent stub qui renvoie un payload énorme → assert le `role:"tool"` du prompt est réduit et le SSE complet.
- Migration `0032` testée par le harness sqlx existant ; e2e chat sessions (rechargement avec tool events).

### 6.8 Docs à synchroniser (AGENTS.md §5)

- `docs/llm-configuration.md` (nouveaux champs `[llm]`), `docs/architecture.md` §3 (flux sortie d'outil : SSE complet / prompt réduit / persistance `chat_tool_events`), `docs/ui_features.md` (pill + alerte 80 % + clic), `examples/*.toml`.

### 6.9 Ordre d'implémentation

1. 6.1 + 6.6 (config seule, faible risque).
2. 6.2 (résumé + pointeur des sorties d'outils) + tests — le plus gros gain.
3. 6.3 (persistance des tool events) + migration + rendu au rechargement.
4. 6.4 (alerte 80 % cliquable).
5. 6.5 (table des fenêtres de modèles locaux).
6. 6.7/6.8 : suite de tests complète + synchro docs, `cargo fmt`, `cargo clippy`, zéro warning (AGENTS.md §2).

**Hors périmètre : toute modification de Strata (harness local).** Le
plan ne touche qu'à nagent et aux règles de session.
