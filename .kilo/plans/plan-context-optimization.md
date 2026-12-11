# Plan — Réduction de la consommation de contexte en session de dev

## Constat

Erreur observée :

> `400 invalid request: request exceeds the context window: prompt (136364 tokens) leaves no room to answer in the context (131072); requests are never truncated`

Le prompt envoyé au modèle dépasse la fenêtre de contexte (131 072 tokens). Comme les requêtes ne sont **jamais tronquées**, la session est bloquée. Le contexte se remplit par accumulation : historique complet des tours, sorties d'outils verbeuses (lectures de fichiers entiers, résultats de tests, diffs, logs), et instructions système/règles projet.

## Causes probables (diagnostic)

1. **Historique non compressé** : chaque tour (message + réponse + tool calls) est rejoué intégralement à chaque requête ; l'accumulation est cumulée.
2. **Lectures de fichiers entiers** : charger des fichiers volumineux (lockfiles, logs, snapshots, fichiers générés) injecte des dizaines de milliers de tokens en une fois.
3. **Sorties d'outils verbeuses** : résultats de tests, `git diff` complets, listes de dépendances, sorties de build non filtrées.
4. **Tâches longues dans une seule session** : plusieurs objectifs différents dans la même session sans « reset ».
5. **Règles/instructions trop lourdes** : fichiers de règles projet (AGENTS.md, règles agent…) chargés à chaque tour.

## Actions correctives

### A. Hygiène de session (immédiat)

- [ ] **Démarrer une session neuve** par tâche/objectif ; ne pas « tirer » une session jusqu'à l'erreur.
- [ ] Avant de changer de session, faire un **résumé de l'état courant** (fichiers modifiés, décisions prises, prochaine étape) et le coller dans la nouvelle session.
- [ ] Utiliser la fonction de **compaction/summarization** de contexte si le client l'expose (résumer les vieux tours plutôt que les garder entiers).

### B. Lecture d'outils économe

- [ ] Lire les fichiers par **plages de lignes ciblées**, jamais entiers au-delà de ~300 lignes.
- [ ] Pour les gros fichiers : utiliser `grep`/recherche de symboles avant lecture, ne charger que le bloc pertinent.
- [ ] **Interdire** de charger : lockfiles (package-lock.json, pnpm-lock.yaml), fichiers générés, bundles, logs bruts, snapshots volumineux.
- [ ] Filtrer les sorties : `git diff --stat` d'abord, diff complet seulement si nécessaire ; tests avec sortie tronquée (`| tail -50`).
- [ ] Éviter de relire un fichier déjà vu dans la session — se fier au résumé déjà en contexte.

### C. Externaliser la mémoire (pattern « mémoire fichier »)

- [ ] Maintenir un fichier `.kilo/memory.md` (court, < 200 lignes) : architecture, décisions, conventions, TODO. Mis à jour à la fin de chaque sous-tâche.
- [ ] Chaque nouvelle session lit **ce fichier** au lieu de re-découvrir le projet.
- [ ] Garder les règles projet minimales et stables ; pas d'exemples longs.

### D. Découpage du travail

- [ ] Découper les tâches en **unités autonomes** vérifiables (≤ ~30 min de travail agent), chacune dans sa propre session ou avec checkpoint.
- [ ] Chaque unité produit un état committable (git) → le contexte n'a plus besoin de porter l'historique.

### E. Garde-fous automatiques (si configurable)

- [ ] Limiter/tronquer les résultats d'outils côté agent (N tokens max par résultat).
- [ ] Activer une **rétention limitée** de l'historique (garder les N derniers tours + un résumé) si le client le supporte.
- [ ] Alerte préventive : avertir à ~80 % de la fenêtre (≈ 105k tokens) pour compacter ou recommencer avant le 400.

## Plan d'application (ordre)

1. **Maintenant** : nouvelle session propre + `.kilo/memory.md` initialisé depuis l'état actuel du projet.
2. **Ensuite** : ajouter les règles de lecture économe (B) dans les règles de l'agent.
3. **Puis** : mettre en place les garde-fous (E) et le découpage des tâches (D).
4. **Vérifier** : mesurer la taille du prompt par tour (si le client l'affiche) ; objectif : rester < 60k tokens par requête pour laisser de la marge.

## Critères de succès

- Plus aucune erreur `context window exceeded` sur une session de dev type.
- Prompt en régime stable < 60k tokens ; pics < 90k tokens.
- Nouvelle session opérationnelle avec seulement `memory.md` + la consigne de la tâche.