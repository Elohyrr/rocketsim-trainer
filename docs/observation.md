# Observation v3 et table d'actions v3 (boost, action précédente, flip, frein à main)

## Observation : 89 valeurs

| Indices | Contenu |
| --- | --- |
| 0–32 | voiture (pos, vit, vit. ang., avant, haut), balle, relatif, `boost/100`, `on_ground`, `has_flip_or_jump` (inchangé) |
| 33–42 | adversaire : pos, vit, avant, présence (nul sans adversaire) |
| 43–76 | **34 pads de boost** : 1 si active, sinon la part du temps de réapparition écoulée (0 = vient d'être prise, → 1 à la réapparition ; 4 s petite, 10 s grosse). Positions fixes, non données. Ordre fixe de l'arène ; vue orange : la pad `j` est celle qui occupe la place symétrique (x, y → −x, −y) |
| 77 | **boost de l'adversaire** / 100 (0 sans adversaire) |
| 78–85 | **action précédente** : accélérateur, direction, tangage, lacet, roulis, saut, boost, frein à main (derniers contrôles appliqués) |
| 86–88 | **flip** : dodge en cours, temps depuis le saut (borné à 1,5 s, ramené à 0–1), roues en contact / 4 |

`has_flip_or_jump` (index 32) couvre déjà « a encore son flip ». `Snapshot` (sim-core) porte désormais `pads` et, par
voiture, `is_flipping`, `air_time_since_jump`, `wheels_contact`, `last_controls` : le client de jeu construit la même
observation que l'entraînement (`rl_env::build_obs`).

## Table d'actions : 144

Les 90 premières sont inchangées (indices 0–89) : les 78 d'origine, puis 78–89 = les 12 actions du sol avec **frein à
main** (virages glissés, demi-tours), dans l'ordre des 12 du sol.

Les 54 suivantes (90–143) sont des **niveaux analogiques ±0,5**, en fin de table pour ne pas décaler les indices :
- **18 actions au sol** : accélérateur ou direction à ±0,5 (dont 2 avec boost : accélérateur à 1, direction ±0,5) ;
- **36 actions aériennes** : roulis ±0,5 × tangage {−1, 0, 1} × lacet {−1, 0, 1} × boost (2 × 3 × 3 × 2).

Pas de ±0,5 sur tangage ni lacet, et pas de niveau analogique avec frein à main ou saut : sans cette restriction la
table dépasserait nettement 144 actions. Les actions ajoutées ont toujours une voisine entière (`ActionTable::parent`).

**Démonstrations et clonage** : `rl_env::demo::nearest_action` ne choisit que parmi les 90 premières (`N_ACTIONS_V2`).
Les démonstrations n'ont donc que des actions entières, comme l'expert qui les joue.

## Compatibilité (chirurgie de poids)

Un réseau de 43 entrées / 78 actions (checkpoint ou `policy.safetensors` de prod) est repris sans perte :
- entrées ajoutées : poids nuls → mêmes logits (acteur et critique) quelles que soient leurs valeurs ;
- sorties ajoutées : poids nuls, biais **−4** (`rl_env::NEW_ACTION_BIAS`) → jamais choisies au départ ;
- `Trainer::load_checkpoint` (formats 89/90, 43/78, 33/78), `Mlp::from_tensors` (`--init-actor`, pool d'anciens, Elo,
  références) agrandissent automatiquement ;
- `rst bot pull`, `rst watch --vs-bot`, `rst play --vs-bot` acceptent encore l'ancien export (43/78 : observation tronquée,
  frein à main jamais choisi) et le nouveau (89/90). Test : `v2_checkpoint_keeps_greedy_actions_and_values` (≥ 99 % d'actions
  gloutonnes identiques sur 1 000 états).

Un réseau de 89 entrées / 90 actions (v3, prod d'avant la v4) passe à 144 sorties sans changer ses décisions :
- chaque action analogique reçoit une **copie des poids** et du biais de son action entière voisine, avec un biais de
  sortie **−8** (`rl_env::ANALOG_LOGIT_GAP`, e^−8 ≈ 3,4·10⁻⁴) : sa probabilité est négligeable au départ ;
- les probabilités des anciennes actions changent de **moins de 1 %** ;
- `policy.json` : `action_table` = `rlgym-144` pour une politique de 144 actions (`rlgym-90` pour les anciennes).

Formats lisibles par les clients (observation / actions) : **43/78**, **89/90** et **89/144** (courant). Un autre nombre
d'actions est refusé (« politique incompatible »).

## Récompense de boost (paliers 5 et 6 seulement, hors drills)

`r = c × (√(boost_t/100) − √(boost_{t−1}/100))`, seulement quand le boost **monte** (ramassage), `c = 0,2` (`BOOST_REWARD`).
Une grosse pad à vide vaut 0,2 (un toucher : 1 au palier 5, 0 au palier 6), une petite à vide ≈ 0,07, une petite à
33 de boost ≈ 0,02, une petite à 80 ≈ 0,005. **Aucune pénalité de dépense** : le bot ose booster, et le gain total est
borné par ce qu'il a dépensé. Le but (+10 / −10 au palier 6) domine : on ne délaisse pas une occasion pour une pad.
Somme nulle : conservée pour le but ; la prime de boost ne l'est volontairement pas (l'adversaire est une copie gelée,
non entraînée, et la prime est une aide à l'apprentissage de l'agent, pas un résultat du match).

Boost de départ : tiré dans 0–100 aux épisodes de match des paliers 5/6 (voiture et adversaire) ; coups d'envoi à 33
(comme le vrai jeu) ; drills inchangés (`docs/drills.md`).

Métriques : `docs/metrics.md` (`trainer_boost_*`).

## Essai local (acteur de prod, palier 5, 9 min, 32 envs, drills 30 %)

Acteur `https://rocketsim.celri.dev/policy.safetensors` (palier 6), critique neuf échauffé 60 itérations (politique figée),
même binaire : **avant** = `--boost-reward 0 --fixed-boost` (comportement antérieur), **après** = défauts (prime 0,2, boost
de départ aléatoire). Les deux runs n'ont pas eu la même charge CPU (168 k vs 315 k pas) : comparer des ratios.

| | avant | après |
| --- | --- | --- |
| taux de but (moyenne par itération, hors échauffement : après seulement) | 0,57 (échauffement) | 0,54 (échauffement) / 0,53 (apprentissage) |
| buts marqués / encaissés | 196 / 14 | 330 / 33 |
| ramassages pour 1 000 pas (petits + gros) | 8,8 | 8,4 |
| boost moyen · part du temps à 0 | 5,0 · 83 % | 5,6 · 80 % |
| Elo de départ (palier 5) | 1414 | 1412 |

Lecture : pas de régression du taux de but ; en 9 min les ramassages ne changent pas encore nettement (la politique est
figée un tiers du temps et le bot reste à 0 de boost ~80 % du temps : marge de progrès, à suivre via `trainer_boost_*` en prod).

## Plan de déploiement (table de 144)

1. **Sauvegarder avant** : `cp -a /data/run /data/sauvegarde-table144-AAAAMMJJ` (checkpoints, `stage`, `policy.json`,
   `explore.json`). C'est le retour arrière : restaurer ce dossier dans `/data/run` puis redéployer l'image d'avant.
2. **Déployer** : le learner reprend le réseau de 90 actions et l'agrandit à 144 (poids copiés, biais −8, voir plus haut).
   Vérifier avant le déploiement que la cible d'entropie reste calée sur 90 actions (`tr.n_actions()`, `crates/learner/src/main.rs`) :
   0,12 × ln 90 ≈ 0,54 nat ; avec 144 elle serait 0,12 × ln 144 ≈ 0,60 nat.
3. **Juger sur au moins 4 à 6 h** de prod (et non sur les premières minutes) :
   - Elo de la politique par rapport à l'ancienne (`docs/self-play.md`) et taux de but au palier courant ;
   - part des actions analogiques choisies dans les épisodes (à mesurer : pas encore de métrique dédiée). Elle doit rester
     modeste, sinon la politique oscille entre niveaux ±0,5 au lieu de tenir un contrôle franc.
4. **Retour arrière** si l'Elo ou le taux de but baisse nettement : arrêter le learner, restaurer la sauvegarde, redéployer
   l'image précédente.
5. **Release** : tag `v0.5.0` (crates `game` et `rst-core` en 0.5.0), posé par Elohyrr après le merge de la PR.
