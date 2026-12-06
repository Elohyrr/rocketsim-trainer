# Diagnostic du boost (bot de prod, palier 6)

Règle d'Elohyrr : rien ne part en prod sans test qui prouve l'effet. Ce document chiffre **pourquoi le bot est à boost vide
76–84 % du temps** (mesuré, sans rien toucher à la prod) et teste **un seul correctif** en A/B hors prod.

## Outil

`learner --measure --policy policy.safetensors [--episodes N] [--seed S] [--vs autre.safetensors] [--json f]`
(`crates/learner/src/measure.rs`). Rejoue la politique en match palier 6 (self-play contre la même politique,
boost de départ aléatoire, 15 Hz, récompenses de prod, politiques **échantillonnées** comme à l'entraînement ;
`--greedy` pour l'argmax) et sort un JSON : usage du bouton boost, pastilles, conditions des essais, décomposition de la
récompense par niveau de boost, entropie, histogramme d'actions, contrôle des observations. Avec `--vs`, un duel
(côtés échangés, mini-matchs de 26 s, fin au but) donne la part de buts de A. `Env` expose pour cela `snapshot()` et
`reward_parts()` (sans effet sur l'entraînement). À lancer dans le pod compilateur (`compiler.sh`), 5 s pour 600 épisodes.

Politique mesurée : `policy.safetensors` de la prod (sha-840bbb8, 144 actions, copiée en lecture seule). Fidélité du
rejeu : boost vide **81 %** (prod 76–84), boost moyen 6,7 (prod 4–12), **1 ramassage / 112 décisions** (prod 114).

## Diagnostic (600 épisodes dont 361 hors coup d'envoi, 109 k décisions)

| Mesure | Valeur |
|---|---|
| Décisions avec le bouton boost à 1 | **100 %** (masse des actions sans boost ≈ 1e-9) |
| … dont à vide (sans effet) | 81 % ; boost réellement brûlé : 11 s par minute |
| Actions utilisées | **6 sur 144**, toutes avec boost (gaz 1, direction ±1, roulis), **jamais de saut, jamais de frein** |
| Durée pour vider un plein (80 → 0) | 3,1 s (le temps du boost continu) |
| Boost brûlé déjà supersonique (≥ 2200 uu/s) | 24 % ; pas vers la balle : 44 % ; en l'air : 2 % |
| Pastilles passées sans être prises (< 400 uu) | 1542 (165 grosses), dont 951 à moins de 300 uu |
| Distance moyenne à la pastille active la plus proche, à vide | 806 uu (grosse : 2194 uu) |
| Ramassages | 1,6 grosse + 6,5 petites par minute |
| `aerial_touch` en match | 0 sur 920 touchers |

**Les conditions des deux essais ne sont pas rares.** `boost < 10 ET balle > 2500 uu, hors kickoff` = **19 % des décisions**,
avec une pastille active à moins de 1500 uu dans 95 % des cas. Ce n'est donc pas la rareté qui explique les échecs. Mais
dans ces états la vitesse vers la balle n'est négative que **18 %** du temps : borner la prime d'approche à ≥ 0
(`APPROACH_CLAMP_EMPTY`) ne change presque rien. Et la décomposition par seconde dans ces états
(approche +0,26, pénalité de vide −0,04, ramassage 0, but encaissé −0,18) montre que la pénalité (0,003 ou 0,02) pèse
peu à côté de l'approche.

**Observations saines** : boost/100 exact, pastilles dans [0, 1], aucune dimension hors ±1,5 (donc pas un problème d'obs).
Entropie moyenne 0,55 nat (cible du régulateur ≈ 0,54), mais portée par la direction et le roulis, pas par le boost.

### Cause racine (prouvée par les chiffres)

Le bit « boost » est **effondré** : la probabilité de toutes les actions sans boost est ≈ 1e-9. Une récompense ne peut pas
le corriger : le gradient de politique d'une action jamais tirée vaut ≈ −π·A ≈ 1e-9·A (entropie : ≈ 2e-8·`ent_coef`),
et pénalités/primes ne changent que l'avantage des actions **tirées**, toutes avec boost. C'est cohérent avec les deux
échecs en prod. L'effondrement est ancien : le point de sauvegarde du palier 6 du 23/11 est à 99,96 % de boost activé,
celui du palier 5 du 18/11 à 98,4 %. À vide le bit n'a aucun effet (même physique), donc rien ne le ramène non plus.

Hypothèse (non prouvée) sur l'origine : la prime d'approche est linéaire en vitesse, donc boost = récompense immédiate, alors
que le coût d'un réservoir vide arrive après l'horizon utile de γ.

## Correctif testé : chirurgie « jumeau sans boost » (`BOOST_TWIN_GAP`)

Un seul changement, **défaut = rien** : `BOOST_TWIN_GAP=G` (absent = comportement actuel). Au chargement d'un checkpoint
repris (`--resume`), **une seule fois** (marqueur `boost-twin-v1` dans `--out`), pour chaque action de sol « gaz 1, sans
boost » le logit de sortie reprend la colonne de poids de l'action avec boost la plus probable de même direction et son biais
vaut celui du parent − G (même principe que `ANALOG_LOGIT_GAP`). Observations et table d'actions inchangées, checkpoints
compatibles. Avec G = 1,5 : masse sans boost 0 → 16 % (5 actions touchées). Fait avant la première collecte (ratio PPO
cohérent). `Trainer::boost_twin_surgery` dans `ppo.rs`.

### A/B hors prod

Même checkpoint prod, même graine (1), mêmes réglages que la prod (`--drill-curriculum`, `DRILL_PROB=0,3`,
`EMPTY_BOOST_PENALTY=0,003`, 4 threads, ≈ 3000 pas/s), deux bras en parallèle dans le pod compilateur. A = témoin, B =
`BOOST_TWIN_GAP=1.5`. Mesure : `--measure` sur 600 épisodes (graine 7) et duels de 4000 épisodes (graine 11).

| Bras (mesure sur 600 épisodes, graine 7) | boost vide | boost moyen | bouton boost à 1 | masse boost hors vide | plein vidé en | boost brûlé supersonique | gros / petits par min |
|---|---|---|---|---|---|---|---|
| prod (checkpoint de départ) | 80,2 % | 7,1 | 100 % | 1,000 | 3,1 s | 24,9 % | 1,63 / 6,97 |
| A témoin, 25 min | 81,0 % | 6,9 | 100 % | 1,000 | 3,1 s | 23,2 % | 1,57 / 6,95 |
| B `BOOST_TWIN_GAP=1.5`, 25 min | **65,8 %** | **13,5** | 51 % | 0,48 | 5,8 s | 18,2 % | 1,53 / 6,97 |
| A témoin, 50 min (3000 épisodes) | 81,5 % | 6,7 | 100 % | 1,000 | 3,1 s | 27,5 % | 1,56 / 6,80 |
| B, 50 min (3000 épisodes) | **53,6 %** | **19,8** | 35 % | 0,30 | 9,2 s | 13,9 % | 1,55 / 6,78 |

Force (duels de mini-matchs, politiques échantillonnées, part de buts du premier nommé, ± 1 écart-type) :

| Duel | 25 min (4000 ép.) | 50 min (3000 ép.) |
|---|---|---|
| A (témoin) contre prod | 50,3 % ± 1,1 | 47,8 % ± 1,4 |
| B contre A | **53,8 %** ± 1,2 | **53,3 %** ± 1,4 |
| B contre prod | **54,6 %** ± 1,2 | **54,1 %** ± 1,3 |

Lecture : le témoin ne bouge pas (la prod seule ne sort pas de l'effondrement), B garde une masse sans boost qui **grandit**
(pas de rechute à 50 min : vide 81 → 66 → 54 %, boost moyen 7 → 13 → 20, gaspillage supersonique 25 → 14 %) et **ne perd pas
de force** (il gagne 53–55 % des buts contre le témoin et contre la prod ; le témoin lui-même est à 48–50 % contre la prod,
donc le bruit est de l'ordre de ±2 points). Le nombre de ramassages par minute ne change pas : le gain vient de la dépense
(boost gardé, plein vidé en 9 s au lieu de 3), pas de plus de pastilles. Cible « vide < 0,6 » atteinte. `aerial_touch` toujours 0
en match.

## Réglage proposé et réserves

À valider par Elohyrr avant tout déploiement : `BOOST_TWIN_GAP=1.5` sur le deployment (une seule application grâce au marqueur ;
retour arrière : retirer la variable, la chirurgie faite reste dans le checkpoint — restaurer `last-start/` si besoin).
Réserves : 2 × 25 min ≈ 9 M pas contre 6,6 Md en prod, une seule graine, une politique d'adversaire (soi-même), pas de
pool ancien ; la force est mesurée en buts de mini-matchs, pas en Elo ; les touchers aériens restent à 0 (le saut est lui
aussi effondré ; même chirurgie à tenter plus tard).
