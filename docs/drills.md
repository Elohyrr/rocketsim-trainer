# Drills de mécaniques

Spec : `docs/specs/decouverte-mecaniques.md` §2.2–2.3 (branche `claude/etude-mecas`), PR 7 du plan (§6).
Idée : **guider par l'état de départ avant de guider par la récompense**. Une part des épisodes commence dans une
situation qui montre une mécanique au bot (balle sur le toit, balle haute…) ; le reste reste du match. Le match et le
self-play ne contiennent **aucun** terme de mécanique : le détecteur y compte, sans récompenser.

## Activation

| Réglage | Défaut | Effet |
|---|---|---|
| `--drill-prob P` du learner, ou variable `DRILL_PROB` | `0` (coupé) | part des épisodes en drill, bornée à [0 ; 0,9]. Conseillé : `0.3` |
| `--drill-weights label=poids,…` ou `DRILL_WEIGHTS` | voir « Pondération » | poids de tirage par drill (labels de la table ci-dessous) ; label inconnu ou poids négatif = le learner refuse de démarrer |
| `--drill-clips` ou `DRILL_CLIPS=1` | coupé | garde aussi les clips des drills de dribble (`roof_still`, `roof_moving`, `dribble_turn`) ; jamais les autres |

Sans effet aux paliers 0 et 1 (`end_on_touch`) : un drill y finirait au premier toucher. Chaque épisode tire d'abord le
drill (probabilité `P`), sinon le coup d'envoi (paliers 5/6), sinon l'apparition aléatoire. Observations et actions
sont inchangées : un checkpoint de prod se reprend tel quel (aucune remise à zéro).

## Les 21 drills (`crates/scenarios`)

Fonctions pures `scenarios::sample(drill, unit)` ; `rl-env` applique l'état (`Env::reset_drill`). Tirage pondéré (voir « Pondération »).

**Boost de départ aléatoire** (tous les drills, `scenarios::random_boost`) : 25 % de 0 à 20, 25 % à 100, 50 % uniforme
sur 0–100, pour apprendre les mécaniques avec ET sans boost. Hors drill, le boost de départ est 33 (ou aléatoire aux paliers 5/6, `docs/observation.md`). Aucune
récompense de boost en drill (la prime de ramassage ne vaut qu'en match, `docs/observation.md`) : les bonus de méca ne dépendent pas du boost restant, donc ne poussent pas à en gaspiller, et rien ne
pénalise de tenter une occasion avec peu de boost.

| Drill (`drill=`) | Départ | Mécaniques visées |
|---|---|---|
| `roof_still` | balle sur le toit d'une voiture à l'arrêt, cap vers le but ±0,6 rad | dribble, flick |
| `roof_moving` | idem, voiture à 600–1400 uu/s, balle à la même vitesse | dribble, flick |
| `aerial_touch` | balle à 800–1600 uu de haut, 300–900 devant la voiture au sol, boost 100 | toucher aérien |
| `air_dribble` | balle qui monte (+500–900) et avance, voiture dessous lancée à 600–1100 uu/s, boost 100 | air dribble |
| `wall_ball` | balle qui descend le long d'un mur latéral (x ≈ ±3500–3950), voiture au pied du mur, boost 100 | wall shot, air dribble depuis le mur |
| `flip_reset` | voiture en l'air sur le dos sous la balle ; flip disponible une fois sur deux | flip reset (plus tard) |
| `recovery` | voiture à 300–1500 uu de haut, orientation, vitesse (≤ 1500 uu/s) et vitesse angulaire (≤ 4 rad/s) aléatoires, flip une fois sur deux, balle au sol à > 800 uu | retomber sur les roues, vite, bien orientée |

**Drills v2** (« packs d'entraînement » maison : tout est tiré dans des plages continues, jamais deux fois le même
état, donc rien à apprendre par cœur). Boost de départ aléatoire comme ci-dessus (≥ 40 pour `aerial_high`,
`wall_run`, `shot_lob`). Poids par défaut entre parenthèses.

| Drill | Famille | Départ | Réussite |
|---|---|---|---|
| `dribble_turn` (3) | dribble | balle sur le toit, voiture à l'arrêt (40 %) ou à 300–1100 uu/s, **cap à ±0,8–π du but dans 75 % des cas** (de côté ou dos au but), adversaire **actif** entre 1500 et 4300 en Y, face à la voiture | but |
| `shot_roll` (1,5) | attaquant | balle qui roule vers le but (cap ±0,9 rad, 400–1500 uu/s), voiture 900–2500 uu derrière, cap ±0,7 rad vers la balle | but |
| `shot_bounce` (1,5) | attaquant | balle à 400–1000 uu qui descend (−300 à +200) et avance vers le but, voiture 700–2200 derrière | but |
| `shot_cross` (1,5) | attaquant | centre : balle à 2600–3600 du centre, lancée vers le devant du but (balistique), voiture dans l'axe | but |
| `shot_lob` (1) | attaquant | balle à 500–1300 uu qui avance vers le but, voiture au sol derrière | but |
| `keeper` (2,5) | gardien | balle tirée vers SA cage (largeur du but, 900–2200 uu/s, balistique) depuis (±3000, −3500…0), voiture en y −4600…−2200 (devant sa cage), cap vers la balle ; **6 s** | arrêt sans but encaissé |
| `aerial_high` (1) | aérien | balle à 900–1700 uu en mouvement, voiture au sol à 800–2200 | toucher en l'air (balle > 300) |
| `wall_run` (1) | mur | balle qui longe et monte le mur latéral (x 3700–3980, +600–1600 en Y), voiture au pied du mur | but |
| `rebound` (1,5) | récupération | balle repartie du mur du fond (y 3800–4900, −500 à −1800 uu/s), voiture à mi-terrain | but |

Les épisodes courts (horizon `Env::max_steps`) : gardien 6 s ; `shot_roll/bounce/cross`, `rebound` 10 s ;
`shot_lob`, `aerial_high`, `wall_run` 8 s ; `dribble_turn` 20 s (autres : `max_steps` du palier).

Pas de drill « plafond » ni de speed flip/wave dash/half flip (pas d'état de départ utile : ils se jouent depuis le
kickoff ou le sol).

## Drills v3 (`flip_shot`, `turnaround`, `flick`, `rings`)

Constat d'Elohyrr + compteurs de prod : 0 flick, 0 half flip, 0 speed flip, 0 wave dash ; le bot ne frappe jamais la
balle en flippant et fait demi-tour en roulant. Mêmes règles que v1/v2 : bonus ≤ 10 % d'un but (1,0), décroissants
`b0/√(1+n/N)`, jamais en match, hors curriculum/Elo/garde-fou. Poids par défaut : `flip_shot` 3, `turnaround` 2,
`flick` 2, `rings` 1,5 (la part globale des drills reste `--drill-prob`).

| Drill | Départ | Bonus | Réussite |
|---|---|---|---|
| `flip_shot` (3) | balle au sol (70 %) ou basse (z 110–260), à l'arrêt ou roulante, à 700–1600 devant la voiture lancée (700–1500 uu/s), but dans l'axe ou en angle ; adversaire garé ; 8 s | méca `flip_shot` : 0,5, payée si la balle part vers le but à > 1 000 uu/s (sinon en attente d'un but ≤ 3 s) | but, ou flip shot à > 1 000 uu/s |
| `turnaround` (2) | voiture au sol, cap tourné de 150–180° par rapport à la balle (1 500–3 200 uu) ; 40 % à l'arrêt, 30 % roulant vers l'avant, 30 % en marche arrière vers la balle ; 6 s | 0,8 × part du retard (plein à ≤ 0 s, nul à ≥ 1,6 s ; retard = temps − progression vers la balle / 1 400) quand la voiture, au sol, fait face à la balle (≤ 30°) avec ≥ 1 400 uu/s vers elle ; + 0,2 une fois si `half_flip` détecté | critère de temps rempli |
| `flick` (2) | balle sur le toit, voiture à 500–1400 uu/s, cap vers le but ±0,9 rad, **adversaire actif** à 1 200–2 600 devant ; 15 s | `flick` 0,6 payé si la balle part vers le but à > **1 500** uu/s (le seuil du `flick` passe de 500 à 1 500 pour tous les drills) ; but ≤ 6 s après un flick : +0,5 (existant) | but, ou flick à > 1 500 uu/s |
| `rings` (1,5) | 3–6 anneaux virtuels (rayon 260–380, z 250–1400, 40 % près d'un mur), voiture au sol, boost 100 ; 20 s | 0,8 réparti sur les anneaux (ordre imposé, orientation libre) + jusqu'à 0,2 de temps (nul à 3 s × anneaux) | tous les anneaux |

**Anneaux : aucune collision.** Un anneau est traversé quand le segment parcouru entre deux décisions passe à moins
du rayon de son centre (`drill::RingTrack`). L'observation ne change pas de forme (le checkpoint de prod se reprend
tel quel) : **la « balle » vue par l'agent est le prochain anneau**, immobile (`Env::with_ghost_ball`) ; la vraie balle
reste au sol, loin. La récompense d'approche aussi vise l'anneau. Les anneaux ne sont **pas** ajoutés à la trajectoire
des clips de drill (optionnel dans la consigne, non fait : `--drill-clips` ne couvre que dribbles et flick).

**`flip_shot` (50ᵉ mécanique, `mechanics::ext_hit`)** : dodge avant ou diagonal (secteur 0, 1 ou 7) au plus 30 ticks
(0,25 s) avant le toucher, balle basse (z ≤ 300), au moins 30 uu devant le centre de la voiture dans son repère
(toucher par le nez), gain de vitesse ≥ 300 uu/s. De la famille du flick (clips). Séquences : 2 positives (avant,
diagonal), 4 négatives (dodge latéral, dodge trop ancien, balle derrière, aucun gain). `trainer_mechanic_total` passe
à 50 × 2 séries ; `trainer_drill_bonus_total` gagne `flip_shot` et `half_flip` (11 séries) ; `trainer_drill_rings_total`
(1 série) ; épisodes et succès par drill : 20 + 20 séries.

### Mesure du demi-tour (`cargo run --release -p rl-env --example turnaround_bench`)

Voiture dos à la cible (+Y), boost 100. Deux familles de scripts, **optimisées avec le même budget** (30 000 tirages aléatoires
+ 30 000 mutations d'un paramètre, 6 départs en parallèle) :
- **demi-tour en roulant** : braquage proportionnel ou plein braquage, frein à main (seuil d'angle), marche arrière initiale,
  accélérateur réduit pendant le virage, seuil d'angle du boost (boost permanent possible) ;
- **half flip** (`rl_env::half_flip::HalfFlipScript`) : durée du saut, tangage arrière avant le dodge, instant du dodge,
  composante latérale, début/durée de l'annulation (tangage −1), roulis (début, durée, sens), lacet, instant du boost
  (cosinus du nez avec la cible ; boost maintenu à l'atterrissage et en sortie).

Temps (s) jusqu'à être AU SOL, nez à ≤ 30°, avec ≥ 1 400 uu/s vers la cible (métrique du drill), puis temps pour avoir parcouru
2 000 uu vers la cible (`REACH=2000`, sans condition de cap/vitesse) ; « perdu » = recul maximal du demi-tour en roulant.

| Départ | face + 1 400 : roulant / half flip | perdu (roulant) | 2 000 uu : roulant / half flip |
|---|---|---|---|
| à l'arrêt | 1,27 / 1,41 | 327 uu | 2,25 / 1,93 |
| marche arrière lente 500 | 1,33 / 1,19 | 0 | 2,07 / 1,55 |
| marche arrière rapide 1 400 | 1,42 / 0,98 | 0 | 1,59 / 1,03 |
| marche avant lente 500 (nez à l'opposé) | 1,14 / 1,53 | 417 uu | 2,18 / 2,26 |
| à l'arrêt, boost 0 | 2,50 / 2,90 | 223 uu | 2,86 / 2,54 |
| marche arrière 1 400, boost 0 | 2,82 / 0,98 | 0 | 1,59 / 1,15 |

**Lecture.** Le jeu de paramètres unique retenu comme référence (`half_flip::REFERENCE`, optimisé sur la somme des temps
de 4 départs) donne 1,52 / 1,27 / 1,16 / 1,67 s (face + 1 400) et 2,07 / 1,73 / 1,10 / 2,35 s (2 000 uu) ; un réglage par
départ gagne 0,1–0,2 s de plus (c'est le tableau). Les écarts ± 0,1 s entre deux recherches sont du bruit d'optimisation.

**Pourquoi la conclusion v3 (« le half flip ne gagne qu'en marche arrière ») était incomplète.**
1. *La métrique « face + 1 400 »* ne mesure que l'instant où l'on est prêt. Un saut en l'air dure ≈ 0,9–1,2 s (gravité 650,
   saut de 300 uu/s : on ne peut pas atterrir plus tôt), donc le half flip n'est « prêt » qu'après 1,2–1,5 s depuis l'arrêt,
   alors que le demi-tour en roulant, plein braquage + frein à main, y est en 1,1–1,3 s. Mais pendant ce temps le half flip
   **avance** vers la cible (le dodge arrière ajoute ≈ 500 uu/s vers elle : y = +950 à +1 100 uu au moment du critère) alors que le
   demi-tour en roulant **recule** de 330–420 uu (ou reste sur place). En temps pour parcourir 2 000 uu (ou en « retard » =
   temps − progression/1 400) le half flip gagne de 0,3 s à l'arrêt, 0,5 s en marche arrière lente, 0,6 s en marche arrière rapide ;
   il perd seulement en marche avant lente, nez à l'opposé (≈ 0,1 s : le roulant tourne presque sur place avec l'élan).
2. *Sans boost* l'écart est énorme en marche arrière (0,98 s contre 2,8 s : le half flip garde la vitesse, le roulant doit
   freiner puis réaccélérer).
3. *Ce qui reste vrai* : vu du seul critère de cap + vitesse, depuis l'arrêt ou en avançant, le demi-tour en roulant bien
   fait (powerslide + boost) est aussi rapide. RocketSim reproduit donc l'avantage du half flip, mais c'est un avantage de
   **distance / vitesse conservée**, pas de rotation plus rapide. Paramètres RocketSim impliqués : un half flip qui réussit
   demande l'annulation dès 0–6 ticks après le dodge (le tangage arrière du dodge dure ≈ 0,65 s sinon), un roulis
   ±1 d'environ 0,1–0,4 s et du lacet pendant l'annulation ; le boost en l'air (nez vers la cible) vaut ≈ 990 uu/s², contre
   ≈ 1 600 + 990 au sol, d'où l'intérêt de poser les roues vite.

**Barème retenu** : le drill note le *retard* (temps − progression vers la cible / 1 400 uu/s) au lieu du temps seul. Mesuré
(roulant / half flip de référence) : arrêt 1,25 / 0,75 ; marche arrière lente 0,84 / 0,38 ; rapide 0,52 / −0,37 ; avant lente
1,17 / 1,09. Plein tarif à ≤ 0 s, rien à ≥ 1,6 s : le half flip est récompensé là où il est réellement meilleur, le demi-tour en
roulant garde une part correcte (≈ 20–45 %) et reste le bon choix quand il gagne. Le bonus unique de 0,2 pour un `half_flip`
détecté est conservé (0 half flip vu en production : sans lui l'exploration ne trouve pas la mécanique).

**Séquence de référence** (`rl_env::half_flip::REFERENCE`, test `reference_bat_le_demi_tour_en_marche_arriere`) : saut de
2 ticks → tangage arrière (pitch +1) 4 ticks → dodge arrière → annulation (pitch −1 + lacet) dès 2 ticks après le dodge →
roulis +1 à 8 ticks après le dodge pendant 45 ticks → boost dès que le nez passe l'horizontale vers la cible, maintenu à
l'atterrissage → sortie en ligne droite (braquage proportionnel au cap). `turnaround_bench ref` la recalcule ;
`turnaround_bench best` (variables `V0`, `REACH`) trace une exécution.

### Recherche : maps workshop dans RocketSim (non implémenté)

- Les maps workshop (anneaux, parcours d'obstacles, shooting) sont des cartes UDK de joueurs, distribuées par le Steam
  Workshop (sous Epic : chargeur communautaire). Leur géométrie de collision est dans des paquets Unreal (`.upk`), format
  propriétaire de Psyonix/Unreal, **non documenté, non vérifié ici** (la recherche web n'a rien donné de précis).
- RocketSim lit des meshes de collision `.cmf` (16 pour soccar, chargés depuis un dossier, avec un contrôle de hash
  qui n'est qu'un avertissement pour les fichiers de `rl_arena_collision_dumper`, d'après son README) : charger une map
  custom reviendrait à extraire ses collisions en `.cmf` et à les substituer aux meshes standard. Les parois, boosts et
  buts sont codés en dur pour l'arène soccar : une arène arbitraire n'est pas prévue, et le même fichier de
  substitution est global au processus (une seule géométrie par entraînement).
- Licence : maps et géométrie appartiennent à leurs auteurs et à Psyonix ; aucune redistribution dans ce dépôt public
  (même règle que les meshes soccar : `scripts/fetch-meshes.sh`).
- Faisabilité : **faible à moyenne et coûteuse** (extraction `.upk`, conversion `.cmf`, boosts/buts à décrire). Les
  anneaux virtuels de `rings` donnent déjà l'essentiel (passage dans l'air et près des murs) sans changer la physique.
  Décision : ne pas l'implémenter.

## Drill `boost_run` (21ᵉ) et gestion du boost

Voiture à 0–20 de boost, gros pad à 600–2000 uu (cap ±0,8 rad vers lui, à l'arrêt ou jusqu'à 900 uu/s), balle à plus de
3500 uu (et de 2500 du pad). Les pads sont remplis au reset (`reset_kickoff` de la simulation : un épisode précédent a pu
en vider). Horizon 12 s. **Bonus** (drill seulement, plafonnés à 10 % du but, décroissants comme les autres) : gros pad pris
(gain de boost ≥ 40 en une décision) +0,3, puis premier toucher envoyant la balle vers le but à plus de 300 uu/s +0,5,
qui réussit le drill et le termine. Un toucher *avant* le pad ne paie rien. Poids 1,5. Récompenses de match associées :
`docs/rewards.md` (prime ×2, pénalité de vide balle loin).

## Curriculum automatique par drill (`--drill-curriculum`)

Constat de prod (4 h) : réussite `keeper` 0,1 %, `aerial_touch` / `aerial_high` / `air_dribble` 0 %, `rings` 0,1 %,
`wall_run` 3,8 %, `rebound` 2,5 % : trop durs, donc aucun signal. Chacun des 7 drills de `scenarios::CURRICULUM` a un
**niveau de difficulté 0..1** (`scenarios::sample_at`) : 1 = le drill d'origine (tirage identique à `sample`, testé),
0 = la version la plus facile ; les ranges sont interpolées linéairement (même nombre de tirages `unit()` à tout niveau).

| Drill | Niveau 0 | Niveau 1 |
|---|---|---|
| `keeper` | tir **roulé à plat** à 520–800 uu/s (plancher = `KEEPER_THREAT_SPEED`, sinon pas de « menace » donc pas d'arrêt possible), but ±400, balle au sol départ y −3300…−2800, voiture déjà sur la trajectoire à y −4200, cap ±0,15 rad | cloche balistique à 900–2200 uu/s, voiture au hasard devant la cage |
| `aerial_touch` | balle immobile à 250–330 uu, 0–80 devant la voiture (elle lui tombe dessus : un saut la touche), boost 100 | 800–1600 uu, 300–900 devant, balle en mouvement |
| `aerial_high` | balle immobile à 250–330 uu, voiture à 0–80 en dessous, boost 100 | 900–1700 uu, 800–2200, balle en mouvement |
| `air_dribble` | balle 300–450 uu qui monte de 200–400, voiture 100–250 devant-dessous à 300–500 uu/s, boost 100 | 300–600, +500–900, 300–600 |
| `rings` | 1–2 anneaux, rayon 380–500, espacés de 450–700, bas (z ≤ 400), pas de mur | 3–6 anneaux, rayon 260–380, 800–1500, z jusqu'à 1400, 40 % au mur |
| `wall_run` | balle z ≤ 450, vitesse 300–600, voiture à 400–900 en arrière, boost 100 | z ≤ 800, 600–1600, 900–2000 |
| `rebound` | balle 300–700 uu/s, voiture à y 2400–3200, cap ±0,32 rad, départ 0–600 uu/s | 500–1800 uu/s, y 800–2800, ±0,8 rad |

Critère de réussite des 3 drills aériens (toucher en l'air, voiture décollée) : balle à plus de `130 + 170 × niveau` uu
(300 au niveau 1 comme avant, 130 au niveau 0 : la balle facile tombe sur la voiture, un saut suffit).
**Résolubilité testée** (`cargo test -p rl-env`) : un script naïf (conduire vers la balle) arrête 47 % des tirs du gardien au
niveau 0 (14/30) ; un script « saut + boost nez en l'air » touche 19/40 au niveau 0 d'`aerial_touch` contre 1/40 au niveau 1.

**Règle** (`learner::drill_curriculum`) : fenêtre d'au moins 100 épisodes par drill, jugée puis remise à zéro ; taux de
réussite (`success` de la table « Métriques ») **> 50 % → niveau + 0,05**, **< 15 % → − 0,05**, entre les deux stable.
Sans fichier les niveaux démarrent à 0. Persistance : `<out>/drill_levels.json` (`{"keeper":0.35,…}`), réécrit à
chaque changement, donc sur le PVC à côté du checkpoint ; repris au redémarrage. Drills hors curriculum : toujours à
leur niveau complet. Désactivé (défaut) : tous les drills au niveau 1, comportement d'avant. Le niveau est partagé par
tous les envs (atomiques dans `EnvConfig::drill_levels`), sans remise à zéro des envs. Métrique :
**`trainer_drill_difficulty{drill}`** (gauge, 7 séries, seulement si le curriculum est actif).

## Pondération

`Drill::DEFAULT_WEIGHTS` (ordre de `Drill::ALL`) : les 7 drills de la v1 à 1, v3 : `flip_shot` 3, `turnaround` 2, `flick` 2, `rings` 1,5 ; `dribble_turn` 3, `keeper` 2,5,
`shot_roll`/`shot_bounce`/`shot_cross`/`rebound` 1,5, `shot_lob`/`aerial_high`/`wall_run` 1 (≈ 21 au total : un drill
sur 7 est un virage de dribble). `--drill-weights dribble_turn=5,keeper=0` surcharge ces valeurs ; un poids à 0
retire le drill. Poids tous nuls : tirage uniforme.

## Opposition : adversaire garé, sauf `dribble_turn`

En drill, l'adversaire (paliers 5/6) est **garé immobile** près de sa cage (x ∈ ±1500, y = 4600) et la politique
adverse est ignorée. Raisons : (1) on montre la mécanique, pas la défense : un adversaire actif transforme 30 % des
épisodes en match bruité, avec des conflits de ballon qui masquent le signal ; (2) c'est déterministe pour le
détecteur et le bonus d'utilité (balle vers le but) ; (3) la voiture adverse reste dans la simulation, donc la forme
des observations et le self-play vectorisé ne changent pas. L'adversaire garé est inoffensif ; une balle bien frappée
passe à côté. La confrontation reste dans les 70 % de matchs.

**Exception v2 : `dribble_turn`.** Le constat d'Elohyrr (bon joueur) sur les clips : balle sur le toit, le bot va
toujours tout droit ; il sait redresser un départ en virage mais pas tourner une fois la balle posée, et il craint un
bot qui dribble en ligne droite sans flick. Ce drill garde donc l'adversaire **actif** : placé entre 1500 et 4300 en Y,
face à la voiture, il joue avec la politique adverse (self-play comme en match ; sans self-play il reste inerte, comme
avant). Raison : sans défenseur, tourner n'est pas nécessaire, juste plus lent ; avec un défenseur le virage devient la
condition pour marquer. Conflits de ballon inclus : c'est voulu pour cette famille seulement.

## Bonus de méca (drills uniquement) — `crates/rl-env/src/drill.rs`

Versés par `EpisodeBonus` à partir des `Counts` du détecteur (`mechanics::Detector`, API inchangée : seule la
différence de compteurs sur un pas compte, donc valable avec les règles actuelles comme avec les règles durcies).

- **Faibles** : `b0` par mécanique, plafonné à 10 % du but (`0,1 × goal_reward` = 1,0 pour +10). Flip reset 1,0 ;
  air dribble, ceiling shot 0,8 ; flick 0,6 ; wall shot 0,5 ; aérien, double touch 0,4 ; dribble 0,3 ; toucher simple
  et speed flip / wave dash / half flip : 0.
- **Une fois par occurrence**, **≤ 2 par épisode**.
- **Utiles** : payé si la balle va vers le but adverse à plus de 500 uu/s (au pas de détection) ; sinon l'occurrence
  attend et est payée si un but arrive dans les 3 s (360 ticks). Un dribble sur place ne paie rien.
- **Décroissants** : `b = b0 / √(1 + n/N)`, `N = 1000`, `n` = bonus de cette mécanique payés sur la dernière heure
  (fenêtre glissante, registre `BonusLedger` partagé par tous les envs et les paliers ; remis à zéro au redémarrage).
- Jamais en match ni en self-play : `bonus` n'est calculé que si l'épisode est un drill.

### Bonus de dribble de virage (v2)

Détecteur : `dribble_turn` (42ᵉ mécanique, `mechanics::ext_carry`). Pendant un portage au sol à plat (fenêtre toit du
dribble), le cap du nez change d'au moins 45° (cumul signé, `DRIBBLE_TURN_MIN_ANGLE` = 0,785 rad) en roulant à plus
de 250 uu/s ; une fois par portage. Le détecteur ne récompense rien ; il compte en match comme en drill, ce qui
permet de voir si le virage appris en drill est réutilisé en match. Cas scriptés : virage de 80° positif ; ligne droite
et 29° négatifs.

Bonus (drills seulement, plafonnés à 10 % du but, décroissants `b0/√(1+n/N)` comme les autres) :

- **virage** : `b0 = 0,2`, payé tout de suite (pas besoin d'une balle qui file vers le but : une balle portée n'y va
  pas), 3 par épisode au plus, sans consommer le plafond de 2 bonus classiques ;
- **but après virage ou flick** : un but dans les 6 s (720 ticks) qui suivent un `dribble_turn` ou un `flick` rapporte
  0,5 (une fois, registre horaire propre). Un dribble en ligne droite, même suivi d'un but, ne rapporte pas ce bonus :
  c'est la correction visée.

### Gardien (drill `keeper`)

Un toucher de l'agent qui arrête une balle qui menaçait sa cage (vitesse vers −Y ≥ 500 uu/s avant, < 200 après) est un
**arrêt** : +1,0 (plafonné, décroissant, registre propre), l'épisode finit 1,5 s plus tard (dégagement). But encaissé :
la pénalité de but contre son camp du palier (5) **plus** −1,0 propre au drill ; l'épisode finit sur le but.

### Bonus de récupération (drill `recovery`)

Suivi dans `drill::RecoveryTrack` (pas dans le détecteur : l'ajouter à `mechanics` créerait 2 séries `mechanic` de
plus ; une métrique dédiée `trainer_drill_recovery_total{outcome}` suffit). Premier contact du châssis avec le terrain
(`world_contact` ou `on_ground`) ; verdict 24 ticks (0,2 s) plus tard ; fin de l'épisode 120 ticks (1 s) après le
contact. Verdicts :

- `good` : au moins 3 roues au sol, **vite** (temps en l'air ≤ 1,3 × la chute libre prévue + 0,25 s), nez à moins de
  60° de la direction utile (horizontale), et ≥ 400 uu/s de vitesse dans cette direction : bonus 0,3 (plafonné à 10 %
  du but, une fois, décroissant `b0/√(1+n/N)` avec son propre compteur horaire) ;
- `wheels` : sur les roues mais une condition manque ; `bad` : toit ou côté ; `none` : jamais retombée.
- Direction utile : vers la balle ; vers son propre but (−Y) si la balle est à plus de 500 uu derrière la voiture
  (plus proche de son but).

## Exclusions

- Les épisodes de drill sont **hors** des stats de curriculum (taux de but, promotion), de l'Elo / du pool du
  self-play, des compteurs d'épisodes et de récompense moyenne (comme les kickoffs).
- Le **garde-fou d'entropie** et l'entropie loguée sont mesurés sur les seules décisions de match ; les drills
  entraînent quand même la politique (perte PPO normale). Si un rollout est entièrement en drill, repli sur toutes
  les décisions.
- Pas de clips pendant un drill (une méca provoquée par l'état de départ n'est pas une « découverte »).

## Métriques

- `trainer_drill_episodes_total{drill}` (16 séries) ; **`trainer_drill_success_total{drill}`** (16 séries, réussite
  par famille : but pour les tirs, dribbles, `wall_*`, `rebound` ; arrêt sans but encaissé pour `keeper` ; toucher en l'air
  balle > 300 uu pour `aerial_touch`, `air_dribble`, `aerial_high` ; flip reset vu pour `flip_reset` ; verdict `good` pour
  `recovery`) ; `trainer_drill_dribble_goal_total` (buts payés après virage/flick) ; `trainer_drill_saves_total` ; `trainer_drill_recovery_total{outcome}` (good, wheels, bad, none) ; `trainer_drill_bonus_total{mechanic}` (9 séries : celles qui ont
  un `b0 > 0`, dont `dribble_turn`) ; `trainer_mechanic_total{context="drill"}` (le label existait déjà).
- Les compteurs de match (`context="match"`) ne contiennent pas les mécaniques vues en drill : c'est ce qui permet
  de dire si une méca apprise en drill est **réutilisée spontanément en match**.

Séries ajoutées par la v2 : 9 (épisodes) + 16 (succès) + 1 (bonus) + 2 (compteurs) = 28 (≤ 30) + 2 pour le label
`dribble_turn` de `trainer_mechanic_total` (match/drill). Le garde-fou de séries du test passe de 200 à 250 ; la
limite dure reste 500.

## Packs d'entraînement de la communauté : pas d'import

Question : importer de vrais packs (Custom Training de Rocket League) pour en tirer des états initiaux ? Recherche
faite le 2026-11-19 (sources publiques, non vérifiées sur fichiers réels) :

- **Fichiers locaux `.Tem`** (dossier `TAGame/Training` du jeu) : sérialisation Unreal binaire propriétaire, non
  documentée. Un décodeur open source existe (RocketRP, C#, licence MIT : `RocketRP.TrainingCLI -f pack.tem -p`
  sort du JSON), mais le schéma n'est pas publié et je n'ai pas pu le vérifier sur un vrai fichier ici.
- **BakkesMod** : pas de format d'échange standard ; le plugin VersatileTraining exporte du JSON sans schéma public.
- **Sites et codes de packs** (Prejump, codes `XXXX-XXXX-XXXX-XXXX`) : pas d'API publique, conditions d'utilisation et
  droits des auteurs de packs non lisibles ; ce sont des créations de joueurs, hébergées sur le service de Psyonix.
  Aucune source dont la redistribution soit clairement permise.

Décision : **pas d'importeur ni de packs dans ce dépôt public** (pas de source légale vérifiable, schéma `.Tem` non
vérifié ; un téléchargeur serait du scraping de contenu tiers). À la place, le générateur de la v2 reprend le principe
des packs (balle + voiture + vitesse + boost, par famille de situation) avec des plages continues écrites ici. Pour
utiliser ses propres packs plus tard : les convertir en JSON avec RocketRP sur ses fichiers `.Tem` locaux, puis
ajouter une famille de `scenarios` qui lit ce JSON (position, vitesse, rotation de la balle ; position, rotation,
vitesse, boost de la voiture) — à faire hors dépôt public.

## Essai local et mesures

Acteur de prod (`https://rocketsim.celri.dev/policy.safetensors`, palier 5), `--stage 5 --init-actor … --critic-warmup 20`,
sur le nœud partagé (2 vCPU), sans clips.

**Détecteur v2 (strict, défaut) et drills.** Les bonus ne lisent que `Counts` : ils marchent avec v1 et v2 sans
changement (`--detector-v1` garde les règles d'origine). Les règles v2 (dribble ≥ 0,5 s et 600 uu avec balle sur le
toit, aérien avec décollage volontaire et balle > 500 uu) tiennent dans un épisode de drill (400 décisions = 26 s au
palier 5 ; un dribble n'a besoin que de 0,5 s) : la durée n'a pas été changée. Le détecteur est remis à zéro à chaque
drill en gardant sa version.

Essai v2 de 9 min, `--drill-prob 0.3` (≈ 2 490 épisodes de drill, ≈ 355 par drill) : taux de but en match 0,920
(0,928 sans drills avant la v2 : pas d'effondrement ; les drills n'entrent pas dans ce taux).

- mécaniques vues **en drill** (v2) : touch 5 724, flip_reset 8, wall_shot 8, dribble 5 ; en match : touch 11 644,
  wall_shot 35, dribble 4 ;
- bonus payés : flip_reset 4, wall_shot 8, dribble 5 (aerial_touch, air_dribble, flick, double_touch : 0 : l'acteur de
  prod ne décolle pas volontairement vers la balle, ce que la v2 exige ; avec la v1 du même acteur : aerial_touch 200 en
  7,5 min) ;
- récupération : good 27, wheels 159, bad 159 : l'acteur de prod retombe sur le toit ou le côté dans près de la moitié
  des cas, c'est ce que le drill doit lui apprendre.

### Essai drills v2 (17 min, avant le rebase sur l'observation v3)

Acteur de prod, palier 5, `--drill-prob 0.3`, poids par défaut, `--no-clips`, 3,58 M pas (1 748 itérations, ≈ 3 400
pas/s sur 2 vCPU), observation 43 / 78 actions.

- **Non-régression** : buts / (buts + buts contre son camp) en match **0,919** (0,923 · 0,925 · 0,906 · 0,922 · 0,915 par
  tranche de 350 itérations ; 0,920 avant la v2) ; toucher 0,93 ; Elo 1373 (palier 5 : 52 %).
- **Réussite par famille** (épisodes → réussis) : `roof_still` 67 % (180/270), `roof_moving` 62 %, `wall_ball` 51 %,
  `shot_roll` 45 % (182/404), `shot_bounce` 38 %, `shot_lob` 37 %, **`dribble_turn` 32 % (253/786)**, `shot_cross` 23 %,
  `flip_reset` 3 %, `rebound` 4 %, `wall_run` 3 %, `recovery` 8 % (20 `good`/264) ; 0 pour `keeper` (0/692),
  `aerial_touch`, `air_dribble`, `aerial_high` : l'acteur de prod ne défend pas et ne décolle pas volontairement.
- **Mécaniques** : `dribble_turn` vu 1 fois en match et jamais en drill sur 786 épisodes (l'acteur de prod ne tourne
  pas avec la balle : c'est le défaut à corriger) ; aucun but payé après virage/flick, aucun arrêt, bonus payés :
  `wall_shot` 14, `flip_reset` 4, `dribble` 1.
- Le gardien de cet essai tirait à 1300–2600 uu/s (aucun arrêt sur 692) ; la v2 finale le ralentit à 900–2200 pour
  qu'un arrêt reste possible au début de l'apprentissage (non remesuré).
- Taux de succès à lire comme un point de départ, pas un objectif : ils montrent où l'acteur de prod échoue
  (virage, gardien, aérien, mur, rebond), donc où l'apprentissage doit progresser.

**Après le rebase sur l'observation v3 (89 entrées / 90 actions, #24)** : 5 min, 1,25 M pas (≈ 6 100 pas/s avec #26),
même acteur de prod agrandi automatiquement : buts / (buts + buts contre son camp) **0,902**, toucher 0,92 (5 min
après l'échauffement du critique : bruit d'un essai court, pas de chute) ; réussites par famille du même ordre
(`dribble_turn` 87/252 = 35 %, `shot_roll` 42 %, `shot_bounce` 38 %, `shot_lob` 32 %, `shot_cross` 28 %) ; gardien
(900–2200 uu/s) toujours 0 arrêt sur 221 épisodes avec cet acteur.

### Essai drills v3 (acteur de prod, palier 5, récompenses de vitesse de balle de la prod)

`--stage 5 --init-actor … --critic-warmup 20 --hit-speed-reward 0.5 --ball-goal-reward 0.02 --no-clips`, 2 vCPU partagés.

- **Non-régression** : buts / (buts + buts contre son camp) en match **0,811** avec `--drill-prob 0.3` (10 min, 1,36 M pas : 668 / 156)
  contre **0,814** sans drill (4 min, 0,78 M pas : 564 / 129), même binaire et mêmes réglages : pas de régression. (Les 0,92 des
  essais v2 ci-dessus étaient sans les récompenses de vitesse de balle : non comparables.)
- **Réussite des nouveaux drills** (10 min, épisodes → réussis) : `flip_shot` 37 % (80/215, surtout des buts : le tir au sol
  marche déjà sans flip), `turnaround` 66 % (88/133 : critère rempli en roulant, voir les mesures), `flick` 35 % (47/136),
  `rings` : 31 anneaux traversés sur 101 épisodes, réussite 0 (aucun parcours complet).
- **Mécaniques** : `half_flip` et `flip_shot` **jamais vus** (0 en drill comme en match) avec l'acteur de prod : c'est le
  constat d'Elohyrr, et le bonus ne peut payer que ce qui arrive ; c'est à l'apprentissage de les découvrir. Bonus payés :
  wall_shot 9, dribble 6, flip_reset 1.
- Limites : essai court, un seul tirage, pas de décision statistique ; le barème de `turnaround` de cet essai (temps seul) a été remplacé
  ensuite par le retard (voir « Mesure du demi-tour » : le half flip y est récompensé quand il est meilleur).

## Déploiement conseillé (boost + curriculum de drills)

Image qui contient cette PR, mêmes réglages de prod qu'avant (`--drill-prob 0.3 --hit-speed-reward 0.5 --ball-goal-reward 0.02`)
**plus** :

```
DRILL_CURRICULUM=1      # ou --drill-curriculum : niveaux 0..1 automatiques, persistés dans /data/run/drill_levels.json
# optionnels (défauts = valeurs conseillées) :
BOOST_REWARD=0.4        # prime de ramassage (0,2 avant)
EMPTY_BOOST_PENALTY=0.02    # pénalité de vide balle loin (0 = coupée ; 0,003 avant le correctif boost-vide)
DRILL_WEIGHTS=boost_run=1.5 # défaut, à monter si le boost reste vide
```

- **Format de la politique inchangé** (observation v3 89 / 90 actions, mêmes poids) : le checkpoint de prod se reprend tel quel,
  pas de release `rst` nécessaire. Le fichier `drill_levels.json` est nouveau (absent = niveaux à 0).
- Retour arrière : `DRILL_CURRICULUM` absent = tous les drills au niveau complet (comportement d'avant) ; `--drill-level 1`
  fige tout au niveau complet ; `BOOST_REWARD=0.2 EMPTY_BOOST_PENALTY=0` rétablit les récompenses de boost d'avant.
- À surveiller (Grafana) : `trainer_drill_difficulty{drill}` (monte ?), `rate(trainer_drill_success_total[1h]) / rate(trainer_drill_episodes_total[1h])`
  par drill, `trainer_boost_mean`, `trainer_boost_empty_fraction`, `trainer_boost_pickups_total{size="big"}` et le taux de but.
  Séries ajoutées : +7 (`trainer_drill_difficulty`) +2 (`boost_run` : épisodes, succès) = +9 (≈ 120 au total, sous la limite dure de 500).

## Essai local boost + curriculum (acteur de prod, palier 6, 2 vCPU partagés)

`--stage 6 --init-actor <prod> --critic-warmup 20 --hit-speed-reward 0.5 --ball-goal-reward 0.02 --drill-prob 0.3 --no-clips`,
un seul tirage par bras (bruit large : ~900 buts par bras, écart-type de la part de buts ≈ 0,016). « Avant » = mêmes
réglages avec `--boost-reward 0.2 --empty-boost-penalty 0 --drill-weights boost_run=0` ; « après » = défauts de cette PR
+ `--drill-curriculum` ; « niveau 0 » = `--drill-level 0`.

| Bras | durée / pas | part de buts en match (marqués / total) | boost moyen | part à 0 de boost | gros pads / 100 k pas |
|---|---|---|---|---|---|
| avant | 6 min / 0,67 M | 0,470 (443 / 942) | 3,9–7,2 | 0,79–0,83 | 103 |
| après (v1, 7 min) | 1,40 M | 0,466 (792 / 1700) | 2,9–4,8 | 0,79–0,88 | 105 |
| après (final, 8 min) | 0,77 M | 0,439 (393 / 895) | 4,6–10,2 | 0,70–0,81 | 109 |

- **Buts** : pas d'effondrement ; la dernière série est 2 écarts-types sous « avant », la première à l'identique : bruit
  d'un essai court, à surveiller en prod (`trainer_goals_total`), pas une régression démontrée.
- **Boost** : **aucun effet mesurable en 8 min** (boost moyen ≈ 5, à vide ≈ 0,8, gros pads au même rythme) : un acteur
  de prod qui a appris à ne jamais boost ne change pas de comportement en quelques minutes avec des primes plus fortes.
  Ce test ne prouve que l'absence de casse ; l'effet se juge en prod (heures) sur `trainer_boost_mean`,
  `trainer_boost_empty_fraction` et les gros pads. `boost_run` : 12 % de réussite (7/57) sans entraînement dédié.
- **Réussite au niveau 0** (`--drill-level 0`, 5 min, épisodes → réussis) : **`keeper` 39/115 = 34 %** (1 % avant ce
  réglage de niveau 0, 0,1 % au niveau 1 en prod), `rings` 41/52 = 79 %, `wall_run` 3/32 = 9 %, `rebound` 2/69 = 3 %,
  `aerial_touch` / `aerial_high` / `air_dribble` **0 %** : l'acteur de prod ne saute pas vers la balle. Ces niveaux 0
  sont pourtant résolubles (script de saut : 19/40, voir plus haut) : c'est le signal d'apprentissage qui manquait.
- **Curriculum** : sur 8 min les niveaux n'ont presque pas bougé (jugement tous les 100 épisodes par drill : ~60 en
  8 min ici, des milliers par jour en prod) ; `rings` est monté à 0,05 dans un essai précédent (104/120).
- `rebound` (3 %) et `wall_run` (9 %) restent sous 15 % au niveau 0 : candidats à un niveau 0 encore plus facile si
  le niveau reste à 0 en prod.

Suite : les mécaniques que les drills ne font pas apparaître sont montrées par des séquences scriptées et un clonage de comportement mélangé à PPO (`docs/demonstration.md`).
