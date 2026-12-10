# Diagnostic « humain simple » (bot de prod, palier 6, 1,92 Md de pas)

Question d'Elohyrr : au même nombre de pas que Necto (~2 Md, niveau Diamant), le bot est jugé injouable contre un
humain qui se contente de taper la balle. L'Elo interne (~1515 lissé) ne se mesure que contre nos références (fonceur,
palier 5, best) et ne dit rien du niveau réel. Rien n'a été déployé ni modifié dans le pod : checkpoint copié en
lecture seule (`policy.safetensors`, 89 entrées, 144 actions, 15 Hz, palier 6, sha-b40e3ff).

## Verdict

1. **Pas de bug entre l'entraînement et le jeu.** Le test `crates/game/tests/humain_vs_bot.rs` fait jouer le vrai chemin
   de `rst play --vs-bot` (`World` + `Brain`, 120 Hz fixe, coups d'envoi et remises en jeu, bot orange) contre un humain
   scripté : le bot y marque autant que dans l'env d'entraînement (voir ci-dessous). Lecture du code : même `build_obs`,
   même miroir orange, mêmes ids, même table, même rythme. Glouton (jeu) et échantillonné (entraînement) donnent la
   même force.
2. **Le bot bat l'humain scripté** (chasseur de balle au sol, sans saut) : 70 % des buts dans le vrai jeu, 81 % contre
   la variante défenseur. « Injouable » n'est donc pas reproduit avec ce profil ; ce qui est mesuré, c'est un **chasseur de balle
   au sol ultra-réduit** : 7 actions sur 144, jamais de saut, de frein ni de marche arrière, 0 toucher aérien.
   Un humain qui saute, lobe ou attend le met hors de sa zone d'entraînement ; aucun de nos adversaires ni de nos tests
   n'en fait autant.
3. **Boost** : la chirurgie `BOOST_TWIN_GAP=1,5` a laissé une trace mais le comportement n'est pas corrigé : le bouton boost
   n'est PAS revenu à 100 % (67 % des décisions, masse hors vide 0,64 ; avant 100 %), mais 74 % des pressions sont à vide
   et le réservoir est vide 79 % du temps (moyen 10,6 ; plein vidé en 4,8 s ; 1,65 grosse + 6,1 petites pastilles par minute).

## Outils livrés

- `learner --vs-humain --policy p.safetensors [--episodes N] [--greedy] [--max-steps N] [--boost-prob p] [--noise p]
  [--defend] [--bot idle|charger] [--json f]` (`crates/learner/src/humain.rs`) : mini-matchs de l'env contre l'humain
  scripté (le bot joue bleu une fois sur deux, orange l'autre). `--bot idle|charger` remplace le bot par un adversaire
  immobile ou le fonceur, pour étalonner l'humain.
- `rl_env::human` : l'humain scripté (cap sur un point derrière la balle sur la ligne balle → but, contournement
  quand il est au-delà, boost occasionnel en ligne droite, bruit de direction ; pas de saut) ; `--defend` : il ne
  chasse que si la balle est dans sa moitié, sinon il garde la cage.
- `cargo test -p game --release --test humain_vs_bot -- --nocapture` avec `RST_TEST_POLICY=…` : matchs continus de
  300 s dans le vrai chemin de jeu (`HUMAIN_MATCHS`, `HUMAIN_SECONDES`, `HUMAIN_BOOST`, `HUMAIN_BRUIT`,
  `HUMAIN_DEFENSE`). Sans `RST_TEST_POLICY` il ne fait rien.

## Mesures

Étalonnage de l'humain (env, 200 mini-matchs de 26 s, glouton) : contre un adversaire immobile il marque 61 buts, l'immobile
9 (balles lancées dans la cage au départ) ; contre le fonceur de référence il gagne 48-23. Il est donc plus fort que le
fonceur, sans être un bon joueur (65 % des mini-matchs sans but contre un adversaire immobile).

| Situation | Buts bot – humain | Part du bot |
|---|---|---|
| env, mini-matchs 26 s, glouton (400) | 99 – 62 | 61,5 % |
| env, mini-matchs 26 s, échantillonné (400) | 87 – 67 | 56,5 % |
| env, matchs de 2 min, glouton (100) | 54 – 38 | 58,7 % |
| **vrai jeu**, humain chasseur, 20 × 300 s | 91 – 38 | **70,5 %** |
| vrai jeu, humain chasseur plus boosté (70 %) et moins bruité | 94 – 40 | 70,1 % |
| vrai jeu, humain défenseur | 74 – 17 | 81,3 % |
| vrai jeu, humain défenseur boosté | 71 – 18 | 79,8 % |
| coups d'envoi vs fonceur (`--eval-kickoff`, 200) | gagnés 75,5 % | — |
| coups d'envoi vs immobile | gagnés 98 % | — |

(Le test du jeu à 5 × 300 s avait donné 19 – 14 : trop peu de buts pour conclure ; les séries de 20 matchs font foi.)

Politique (`learner --measure`, 600 épisodes, graine 7, glouton et échantillonné concordent) :

| Mesure | Valeur |
|---|---|
| Actions utilisées | **7 sur 144** (gaz 1 ; direction ±1 ; boost avec ou sans ; roulis/tangage sans effet au sol) |
| Direction 0 au sol | ≈ 11 % (via deux actions de tangage + roulis) : le reste est gauche/droite à fond |
| Saut, frein, marche arrière, dodge, air | 0 %, 0 touché aérien en 600 épisodes |
| Entropie | 0,54 nat, portée par gauche/droite ; cible du régulateur 0,12·ln 144 = 0,60 |
| Bouton boost à 1 | 67,5 % (dont 74,6 % à vide) ; masse boost 0,64 (hors vide) / 0,69 (à vide) |
| Boost < 10 / moyen / plein vidé en | 79 % / 10,6 / 4,8 s |
| Ramassages par minute | 1,65 grosses, 6,1 petites ; 192 grosses pastilles passées sans être prises |
| Vitesse moyenne (xy) | ≈ 1330 uu/s ; quasi immobile 3 % du temps |
| Touchers | 3,5 pour 100 décisions, comme l'humain (3,6) ; bot plus proche de la balle que l'adversaire 50–51 % |

Ces chiffres sont ceux de prod (boost vide 0,78, moyen 6,4 dans la mesure de prod ; la différence vient du mélange
d'épisodes de la mesure). Le test hors prod de la chirurgie visait 54 % de vide et un boost moyen de 20 : on en est loin.

## Causes classées

1. **Des mesures qui ne voient pas ce qui manque.** Les références Elo et notre humain scripté jouent au sol, sans saut ni
   défense raisonnée. Le bot est un bon « fonceur » : il bat ces adversaires. Aucun test ne mesure ce qu'un joueur qui
   saute, lobe ou attend lui fait. Tant que ce n'est pas mesuré, « niveau Diamant » n'a pas de sens pour ce bot.
2. **Effondrement de l'espace d'actions (7/144).** Le régulateur d'entropie vise 0,60 nat (`ENT_TARGET_FRAC` = 0,12) : c'est
   ce que l'on observe, donc le bot fait ce qu'on lui demande ; mais avec une entropie déjà portée par gauche/droite,
   saut, frein et dodge ne sont plus jamais explorés. Necto / rlgym-ppo utilisent un `ent_coef` fixe de 0,01 (`docs/exploration.md`).
3. **Pas de signal hors du sol** au palier 6 : but ±10, approche 0,05, pas de prime de toucher, primes aériennes à 0 par
   défaut (`AERIAL_*`, actives seulement dans les drills). Le chemin le plus court vers un but est de foncer en braquant.
4. **Épisodes courts (≈ 26 s) sans notion de défense** ; le drill de gardien ne s'active que si `DRILL_PROB` > 0.
5. **Boost** : symptôme plus que cause (le bouton à vide ne coûte rien, la pénalité de 0,003 est négligeable face à
   l'approche). Voir `docs/diagnostic-boost.md`.
6. **Écart entraînement/jeu** : réfuté (voir verdict 1).

## Correctifs proposés (un seul réglage à la fois, A/B hors prod avant tout déploiement)

Aucun n'est prouvé, donc aucun n'est livré en code. Pour chacun : un fork du checkpoint de prod dans son propre `--out`,
même graine, 25–50 min, puis `learner --measure` (actions utilisées, entropie, saut) et `learner --vs-humain` (avec et
sans `--defend`), et une partie de contrôle jouée par Elohyrr.

- **A. `ENT_MIN=0.01`** (plancher du coefficient d'entropie, au lieu de 1e-4 ; `ENT_MAX` 0,02 plafonne). Attendu : retour
  de la masse sur direction 0, saut, frein. Risque : l'incident du 17–18/11 (cible 1,25 nat, politique détruite, `docs/exploration.md`) : un coefficient plancher n'est pas une cible, mais surveiller le taux de but et monter par paliers (0,001 puis 0,01).
- **B. `AERIAL_SHAPING=1`** (avec `DRILL_PROB=0.3` actif), seulement après A mesuré seul.
- **C. `DRILL_WEIGHTS=keeper=6`** pour apprendre à couvrir la cage ; l'Elo interne peut baisser, c'est attendu.
- **D. `BALL_GOAL_REWARD=0.05`** : signal dense de frappe et de défense, avec le risque « pousse sans tirer » de
  `docs/rewards.md`.
- **Adversaire de test qui saute** : le plus utile avant tout A/B, pour que la mesure voie enfin le défaut. À faire dans
  `rl_env::human`.
