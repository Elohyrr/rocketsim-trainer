//! Adversaire scripté « humain simple » et duel contre une politique (`learner --vs-humain`).
//!
//! L'humain simple conduit comme un joueur qui se contente de taper la balle : il vise un point derrière la balle
//! (côté opposé au but adverse), fonce dessus puis la frappe vers le but adverse. Il ne saute jamais, n'utilise le
//! boost que de temps en temps (ligne droite, balle loin) et se trompe parfois (bruit de direction). Il ne défend
//! pas : il court toujours à la balle. Il joue en coordonnées réelles (bleu vise +Y, orange vise −Y) et choisit
//! l'entrée de la table de 144 actions la plus proche de ses commandes : rien de plus que ce qu'une manette permet.
//!
//! Chaque épisode est un mini-match comme à l'entraînement (fin au but ou au temps) ; le bot joue tantôt bleu,
//! tantôt orange (monde retourné, comme dans `rst play --vs-bot`). Sortie JSON : buts, touchers, boost, temps
//! passé près du but défendu, etc.

use std::path::Path;

use policy_runtime::Policy;
pub use rl_env::human::HumanCfg;
use rl_env::human::human_controls;
use rl_env::{ActionTable, Env, EnvConfig, Opponent, Outcome, Rng};
use serde_json::{Value, json};
use sim_core::{CarSnapshot, Snapshot};

use crate::measure::{match_config, pick};

/// Entrées de la table d'actions de sol sans saut, sans frein à main : (accélérateur, direction, boost) → indice.
pub struct GroundActions {
    list: Vec<(usize, f32, f32, bool)>,
}

impl GroundActions {
    pub fn new(t: &ActionTable) -> Self {
        let list = (0..t.len())
            .filter_map(|i| {
                let c = t.get(i);
                (!c.jump && !c.handbrake && c.pitch == 0.0 && c.roll == 0.0)
                    .then_some((i, c.throttle, c.steer, c.boost))
            })
            .collect();
        Self { list }
    }
    fn nearest(&self, throttle: f32, steer: f32, boost: bool) -> usize {
        self.list
            .iter()
            .filter(|a| a.3 == boost)
            .min_by(|a, b| {
                let d =
                    |x: &&(usize, f32, f32, bool)| (x.1 - throttle).powi(2) + (x.2 - steer).powi(2);
                d(a).total_cmp(&d(b))
            })
            .map_or(0, |a| a.0)
    }
}

/// Décision de l'humain simple traduite en action de la table (l'entrée la plus proche).
pub fn human_action(
    s: &Snapshot,
    me: usize,
    attack_y: f32,
    cfg: &HumanCfg,
    acts: &GroundActions,
    rng: &mut Rng,
) -> usize {
    let c = human_controls(s, me, attack_y, cfg, rng);
    acts.nearest(c.throttle, c.steer, c.boost)
}

#[derive(Default)]
struct Side {
    goals: u64,
    episodes: u64,
}

#[derive(Default)]
struct Stats {
    decisions: u64,
    bot_contact: u64,
    human_contact: u64,
    bot_first: u64,
    human_first: u64,
    bot_boost_empty: u64,
    bot_boost_sum: f64,
    bot_speed_sum: f64,
    bot_still: u64,
    bot_dist_ball_sum: f64,
    bot_own_half: u64,
    ball_own_half: u64,
    bot_behind_ball_def: u64,
    ball_towards_own_goal: u64,
    bot_boost_pressed: u64,
    bot_jump_pressed: u64,
    bot_touch_eps: u64,
    human_touch_eps: u64,
    bot_actions: std::collections::BTreeMap<usize, u64>,
}

const CONTACT_DIST: f32 = 215.0;

/// Résultat d'un duel bot contre humain simple.
#[allow(clippy::too_many_arguments)]
pub fn run(
    policy: &Path,
    episodes: u64,
    seed: u64,
    stage: u32,
    tick_skip: u32,
    greedy: bool,
    max_steps: u32,
    human: HumanCfg,
    bot_kind: &str,
    json_out: Option<&Path>,
) -> Result<(), String> {
    rl_env::init_meshes_from_env().map_err(|e| e.to_string())?;
    let pol = Policy::load(policy).map_err(|e| format!("{}: {e}", policy.display()))?;
    let base = match_config(stage, tick_skip);
    let cfg = EnvConfig {
        kickoff_prob: 0.0,
        opponent: Opponent::SelfPlay,
        max_steps,
        ..base
    };
    let table = ActionTable::rlgym();
    let acts = GroundActions::new(&table);
    let mut env = Env::new(cfg.clone(), seed).map_err(|e| e.to_string())?;
    let mut rng = Rng::new(seed ^ 0x4811_a1a1);
    let (mut bot_blue, mut bot_orange) = (Side::default(), Side::default());
    let (mut human_goals, mut bot_goals, mut timeouts) = (0u64, 0u64, 0u64);
    let mut st = Stats::default();
    for ep in 0..episodes {
        let bot_is_blue = ep % 2 == 0;
        let mut obs = env.reset();
        let (mut first, mut touched_bot, mut touched_hum) = (None::<bool>, false, false);
        loop {
            let snap = env.snapshot();
            let blue_i = env.agent_index(&snap);
            let orange_i = env.opponent_index(&snap).ok_or("pas d'adversaire")?;
            let (bot_i, hum_i) = if bot_is_blue {
                (blue_i, orange_i)
            } else {
                (orange_i, blue_i)
            };
            let hum_attack = if bot_is_blue { -1.0 } else { 1.0 };
            let ha = human_action(&snap, hum_i, hum_attack, &human, &acts, &mut rng);
            let (a, _) = match bot_kind {
                // Étalonnage de l'humain : adversaire immobile (action « rien ») ou fonceur scripté.
                "idle" => (4, Vec::new()),
                "charger" => (
                    env.expert_action(rl_env::charger_steer(&snap, snap.cars[bot_i].id)),
                    Vec::new(),
                ),
                _ if bot_is_blue => pick(&pol, &obs, greedy, &mut rng),
                _ => {
                    let o = env.observe_opponent();
                    pick(&pol, &o, greedy, &mut rng)
                }
            };
            // Mesures avant l'action (état sur lequel le bot décide).
            let bc = &snap.cars[bot_i];
            let hc = &snap.cars[hum_i];
            let dball = |c: &CarSnapshot| {
                ((c.pos[0] - snap.ball.pos[0]).powi(2)
                    + (c.pos[1] - snap.ball.pos[1]).powi(2)
                    + (c.pos[2] - snap.ball.pos[2]).powi(2))
                .sqrt()
            };
            let bd = dball(bc);
            st.decisions += 1;
            st.bot_dist_ball_sum += f64::from(bd);
            let speed = (bc.vel[0].powi(2) + bc.vel[1].powi(2)).sqrt();
            st.bot_speed_sum += f64::from(speed);
            if speed < 200.0 {
                st.bot_still += 1;
            }
            st.bot_boost_sum += f64::from(bc.boost);
            if bc.boost < 10.0 {
                st.bot_boost_empty += 1;
            }
            let ctl = table.get(a);
            if ctl.boost {
                st.bot_boost_pressed += 1;
            }
            if ctl.jump {
                st.bot_jump_pressed += 1;
            }
            *st.bot_actions.entry(a).or_default() += 1;
            // « Sa moitié » : y du côté du but défendu (bot bleu défend −Y).
            let own = if bot_is_blue { -1.0 } else { 1.0 };
            if bc.pos[1] * own > 0.0 {
                st.bot_own_half += 1;
            }
            if snap.ball.pos[1] * own > 0.0 {
                st.ball_own_half += 1;
            }
            if snap.ball.vel[1] * own > 300.0 {
                st.ball_towards_own_goal += 1;
            }
            // Défense : balle dans sa moitié et bot plus loin de son but que la balle.
            if snap.ball.pos[1] * own > 0.0 && bc.pos[1] * own < snap.ball.pos[1] * own {
                st.bot_behind_ball_def += 1;
            }
            let (cb, ch) = (bd < CONTACT_DIST, dball(hc) < CONTACT_DIST);
            if cb {
                st.bot_contact += 1;
                touched_bot = true;
            }
            if ch {
                st.human_contact += 1;
                touched_hum = true;
            }
            if first.is_none() && (cb || ch) {
                first = Some(cb);
                if cb {
                    st.bot_first += 1;
                } else {
                    st.human_first += 1;
                }
            }
            let r = if bot_is_blue {
                env.step_vs(a, Some(ha))
            } else {
                env.step_vs(ha, Some(a))
            };
            if r.terminated || r.truncated {
                let side = if bot_is_blue {
                    &mut bot_blue
                } else {
                    &mut bot_orange
                };
                side.episodes += 1;
                let blue_scored = matches!(r.outcome, Outcome::Goal);
                let orange_scored = matches!(r.outcome, Outcome::OwnGoal);
                let bot_scored = (bot_is_blue && blue_scored) || (!bot_is_blue && orange_scored);
                let hum_scored = (bot_is_blue && orange_scored) || (!bot_is_blue && blue_scored);
                if bot_scored {
                    side.goals += 1;
                    bot_goals += 1;
                } else if hum_scored {
                    human_goals += 1;
                } else {
                    timeouts += 1;
                }
                st.bot_touch_eps += u64::from(touched_bot);
                st.human_touch_eps += u64::from(touched_hum);
                break;
            }
            obs = env.observe();
        }
    }
    let n = st.decisions.max(1) as f64;
    let mut top: Vec<_> = st.bot_actions.iter().map(|(a, c)| (*a, *c)).collect();
    top.sort_by_key(|x| std::cmp::Reverse(x.1));
    let used = top.len();
    let top5: Vec<Value> = top
        .iter()
        .take(5)
        .map(|(a, c)| json!({"action": a, "part": *c as f64 / n}))
        .collect();
    let decided = (bot_goals + human_goals).max(1) as f64;
    let rep = json!({
        "politique": policy.display().to_string(), "adversaire_du_humain": bot_kind,
        "mode": if greedy { "glouton (argmax, comme rst play)" } else { "echantillonne (comme l'entrainement)" },
        "episodes": episodes, "max_steps": max_steps,
        "humain": { "boost_prob": human.boost_prob, "bruit": human.noise },
        "buts_bot": bot_goals, "buts_humain": human_goals, "temps_ecoule_sans_but": timeouts,
        "part_de_buts_bot": bot_goals as f64 / decided,
        "buts_bot_en_bleu": bot_blue.goals, "episodes_bot_bleu": bot_blue.episodes,
        "buts_bot_en_orange": bot_orange.goals, "episodes_bot_orange": bot_orange.episodes,
        "episodes_ou_bot_touche": st.bot_touch_eps, "episodes_ou_humain_touche": st.human_touch_eps,
        "premier_contact_bot": st.bot_first, "premier_contact_humain": st.human_first,
        "contact_bot_par_100_decisions": 100.0 * st.bot_contact as f64 / n,
        "contact_humain_par_100_decisions": 100.0 * st.human_contact as f64 / n,
        "bot": {
            "boost_moyen": st.bot_boost_sum / n,
            "boost_vide_part": st.bot_boost_empty as f64 / n,
            "bouton_boost_part": st.bot_boost_pressed as f64 / n,
            "bouton_saut_part": st.bot_jump_pressed as f64 / n,
            "vitesse_moyenne_xy": st.bot_speed_sum / n,
            "quasi_immobile_part": st.bot_still as f64 / n,
            "distance_moyenne_balle": st.bot_dist_ball_sum / n,
            "dans_sa_moitie_part": st.bot_own_half as f64 / n,
            "balle_dans_sa_moitie_part": st.ball_own_half as f64 / n,
            "balle_vers_son_but_part": st.ball_towards_own_goal as f64 / n,
            "defense_balle_dans_sa_moitie_et_bot_devant_la_balle": st.bot_behind_ball_def as f64 / n,
            "actions_utilisees": used, "top5": top5,
        },
    });
    let text = serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?;
    println!("{text}");
    if let Some(p) = json_out {
        std::fs::write(p, text).map_err(|e| e.to_string())?;
    }
    Ok(())
}
