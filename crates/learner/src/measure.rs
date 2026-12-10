//! Outil de mesure (lecture seule) : `learner --measure --policy policy.safetensors [--episodes N] [--seed S]
//! [--stage 6] [--tick-skip 8] [--greedy] [--vs autre.safetensors] [--json sortie.json]`.
//!
//! Rejoue une politique en match (même config que la prod : palier 6, self-play contre la même politique, boost de
//! départ aléatoire, 40 % de coups d'envoi exclus des statistiques) et chiffre l'usage du boost : part des décisions
//! avec le bouton boost, où il part (sol/air, déjà supersonique, vers la balle, distance à la balle), durée d'un plein,
//! pastilles frôlées sans être prises, distance à la pastille la plus proche à vide, fréquence des conditions des
//! essais de récompense (boost < 10, balle > 2500 uu), décomposition de la récompense par niveau de boost, entropie,
//! et contrôle des observations. `--vs B` ajoute un duel A contre B (côtés échangés) : taux de victoire en buts.
//! Voir `docs/diagnostic-boost.md`. Environnement : mêmes variables que le learner (`EMPTY_BOOST_PENALTY`,
//! `APPROACH_CLAMP_EMPTY`, `BOOST_REWARD`, `EXTRA_*` du correctif), `ROCKETSIM_MESHES_DIR`.

use std::path::Path;

use policy_runtime::Policy;
use rl_env::{
    ActionTable, Env, EnvConfig, N_PADS, OBS_DIM, OBS_DIM_V1, OBS_DIM_V2, Opponent, RewardParts,
    Rng,
};
use serde_json::{Value, json};

const SUPERSONIC: f32 = 2200.0;
const FAR: f32 = 2500.0;
/// Rayon (xy) en dessous duquel une pastille active est « passée » par la voiture.
const PASS_RADIUS: f32 = 400.0;

#[derive(Default, Clone)]
struct Bin {
    n: u64,
    secs: f64,
    parts: [f64; 8],
}

impl Bin {
    fn add(&mut self, dt: f64, p: &RewardParts, total: f32) {
        self.n += 1;
        self.secs += dt;
        let v = [
            p.approach,
            p.touch,
            p.pickup,
            p.empty_penalty,
            p.ball_goal,
            p.hit_speed,
            p.other,
            total,
        ];
        for (a, b) in self.parts.iter_mut().zip(v) {
            *a += f64::from(b);
        }
    }
    fn json(&self) -> Value {
        let per_s = |x: f64| x / self.secs.max(1e-9);
        json!({
            "decisions": self.n, "secondes": self.secs,
            "approche_par_s": per_s(self.parts[0]), "toucher_par_s": per_s(self.parts[1]),
            "ramassage_par_s": per_s(self.parts[2]), "penalite_vide_par_s": per_s(self.parts[3]),
            "balle_vers_but_par_s": per_s(self.parts[4]), "frappe_par_s": per_s(self.parts[5]),
            "autre_par_s": per_s(self.parts[6]), "total_par_s": per_s(self.parts[7]),
        })
    }
}

#[derive(Default)]
struct Stats {
    episodes: u64,
    kickoff_episodes: u64,
    goals: u64,
    own_goals: u64,
    decisions: u64,
    secs: f64,
    // boost = 1
    boost_on: u64,
    boost_on_effective: u64,
    boost_on_while_empty: u64,
    // secondes de boost réellement brûlé, par catégorie
    eff_secs: f64,
    eff_ground: f64,
    eff_air: f64,
    eff_supersonic: f64,
    eff_toward: f64,
    eff_not_toward: f64,
    eff_dist: [f64; 3],
    // niveaux
    boost_sum: f64,
    empty05: u64,
    below10: u64,
    // conditions des essais
    cond: u64,
    cond_toward_neg: u64,
    cond_pad_within_1500: u64,
    cond_nearest_pad_sum: f64,
    cond_empty05: u64,
    far_all: u64,
    empty_nearest_pad_sum: f64,
    empty_nearest_pad_n: u64,
    empty_nearest_big_sum: f64,
    // balle
    ball_dist_sum: f64,
    closer_to_ball: u64,
    // pastilles
    pickups_big: u64,
    pickups_small: u64,
    pass_total: [u64; 2],
    pass_close: [u64; 2],
    pass_while_below10: [u64; 2],
    pass_close_while_below10: [u64; 2],
    // durée d'un plein
    tanks: u64,
    tank_secs: f64,
    // politique
    ent_empty: (f64, u64),
    ent_other: (f64, u64),
    pboost_empty: f64,
    pboost_other: f64,
    // récompense par niveau de boost (avant la décision)
    bins: [Bin; 4],
    bin_cond: Bin,
    bin_not_cond: Bin,
    mech_aerial: u64,
    mech_touch: u64,
    hits: u64,
    /// Probabilité moyenne de chaque action (décisions hors coup d'envoi).
    pmean: Vec<f64>,
    // observations
    obs_max: Vec<f32>,
    obs_min: Vec<f32>,
    obs_boost_err: f32,
    obs_pad_out_of_range: u64,
}

struct PadWatch {
    /// (distance mini, boost à l'entrée, la pastille a été prise, taille grande)
    inside: Option<(f32, f32, bool)>,
}

fn dist_xy(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn softmax(l: &[f32]) -> Vec<f32> {
    let m = l.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let e: Vec<f32> = l.iter().map(|x| (x - m).exp()).collect();
    let s: f32 = e.iter().sum();
    e.into_iter().map(|x| x / s).collect()
}

fn sample(p: &[f32], rng: &mut Rng) -> usize {
    let u = rng.unit();
    let mut c = 0.0;
    for (i, x) in p.iter().enumerate() {
        c += x;
        if u < c {
            return i;
        }
    }
    p.len() - 1
}

pub(crate) fn pick(pol: &Policy, obs: &[f32], greedy: bool, rng: &mut Rng) -> (usize, Vec<f32>) {
    let l = pol.logits(&obs[..pol.obs_dim().min(obs.len())]);
    let p = softmax(&l);
    let a = if greedy {
        p.iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map_or(0, |x| x.0)
    } else {
        sample(&p, rng)
    };
    (a, p)
}

/// Config de match comme en prod (palier `stage`), sans drills.
pub fn match_config(stage: u32, tick_skip: u32) -> EnvConfig {
    let c = EnvConfig::for_stage(stage).with_tick_skip(tick_skip);
    let f = |var: &str| std::env::var(var).ok().and_then(|s| s.parse::<f32>().ok());
    let mut c = EnvConfig {
        hit_speed_reward: 0.5,
        ball_goal_reward: 0.02,
        drill_prob: 0.0,
        ..c
    };
    if let Some(v) = f("EMPTY_BOOST_PENALTY") {
        c.empty_boost_penalty = v;
    }
    if let Some(v) = f("BOOST_REWARD") {
        c.boost_reward = v;
    }
    if std::env::var("APPROACH_CLAMP_EMPTY").is_ok_and(|v| v == "1") {
        c.approach_clamp_empty = true;
    }
    c
}

fn run_diagnostic(
    pol: &Policy,
    cfg: &EnvConfig,
    episodes: u64,
    seed: u64,
    greedy: bool,
) -> Result<Stats, String> {
    let table = ActionTable::rlgym();
    let n_boost_actions: Vec<bool> = (0..table.len()).map(|i| table.get(i).boost).collect();
    let mut env = Env::new(cfg.clone(), seed).map_err(|e| e.to_string())?;
    let mut rng = Rng::new(seed ^ 0x5eed);
    let dt = f64::from(cfg.tick_skip) / 120.0;
    let mut st = Stats {
        pmean: vec![0.0; table.len()],
        obs_max: vec![f32::MIN; OBS_DIM],
        obs_min: vec![f32::MAX; OBS_DIM],
        ..Stats::default()
    };
    for _ in 0..episodes {
        let mut obs = env.reset();
        let kick_ep = env.in_kickoff();
        st.episodes += 1;
        st.kickoff_episodes += u64::from(kick_ep);
        let mut watch: Vec<PadWatch> = (0..N_PADS).map(|_| PadWatch { inside: None }).collect();
        let mut tank_start: Option<f64> = None;
        let mut t = 0.0f64;
        loop {
            let s0 = env.snapshot();
            let me = env.agent_index(&s0);
            let opp_i = env.opponent_index(&s0);
            let car0 = s0.cars[me].clone();
            let kick = env.in_kickoff();
            let (a, probs) = pick(pol, &obs, greedy, &mut rng);
            let opp_obs = env.observe_opponent();
            let (oa, _) = pick(pol, &opp_obs, greedy, &mut rng);
            if !kick {
                for (d, x) in obs.iter().enumerate() {
                    st.obs_max[d] = st.obs_max[d].max(*x);
                    st.obs_min[d] = st.obs_min[d].min(*x);
                }
                st.obs_boost_err = st
                    .obs_boost_err
                    .max((obs[OBS_DIM_V1 - 3] - car0.boost / 100.0).abs());
                st.obs_pad_out_of_range += obs[OBS_DIM_V2..OBS_DIM_V2 + N_PADS]
                    .iter()
                    .filter(|x| !(0.0..=1.0).contains(*x))
                    .count() as u64;
            }
            let ctl = table.get(a);
            let r = env.step_vs(a, Some(oa));
            let parts = env.reward_parts();
            let s1 = env.snapshot();
            let c1 = s1.cars[env.agent_index(&s1)].clone();
            t += dt;
            // pastilles : suivi des passages (sur tous les épisodes, coups d'envoi compris, sans les compter)
            for (i, p0) in s0.pads.iter().enumerate() {
                let p1 = s1.pads.get(i).unwrap_or(p0);
                let d = dist_xy(car0.pos, p0.pos).min(dist_xy(c1.pos, p1.pos));
                let taken = p0.active && !p1.active && c1.boost > car0.boost + 0.01;
                let w = &mut watch[i];
                if taken && !kick {
                    if p0.big {
                        st.pickups_big += 1;
                    } else {
                        st.pickups_small += 1;
                    }
                }
                match (&mut w.inside, p0.active && d < PASS_RADIUS) {
                    (Some((m, _, took)), true) => {
                        *m = m.min(d);
                        *took |= taken;
                    }
                    (None, true) => w.inside = Some((d, car0.boost, taken)),
                    _ => {}
                }
                let leaving = w.inside.is_some() && (!p0.active || d >= PASS_RADIUS || taken);
                if leaving
                    && let Some((m, b, took)) = w.inside.take()
                    && !took
                    && !taken
                    && p0.active
                    && !kick
                {
                    let k = usize::from(p0.big);
                    st.pass_total[k] += 1;
                    st.pass_close[k] += u64::from(m <= 300.0);
                    if b < 10.0 {
                        st.pass_while_below10[k] += 1;
                        st.pass_close_while_below10[k] += u64::from(m <= 300.0);
                    }
                }
            }
            // plein : de ≥ 80 à < 0,5
            if car0.boost < 80.0 && c1.boost >= 80.0 {
                tank_start = Some(t);
            }
            if let Some(t0) = tank_start
                && c1.boost < 0.5
            {
                if !kick {
                    st.tanks += 1;
                    st.tank_secs += t - t0;
                }
                tank_start = None;
            }
            if !kick {
                st.decisions += 1;
                st.secs += dt;
                st.boost_sum += f64::from(car0.boost);
                st.empty05 += u64::from(car0.boost < 0.5);
                st.below10 += u64::from(car0.boost < 10.0);
                let ball = s0.ball.pos;
                let bd_xy = dist_xy(car0.pos, ball);
                let bd3 = dist3(car0.pos, ball);
                st.ball_dist_sum += f64::from(bd3);
                if let Some(o) = opp_i {
                    st.closer_to_ball += u64::from(bd3 <= dist3(s0.cars[o].pos, ball));
                }
                let speed = car0.vel.iter().map(|v| v * v).sum::<f32>().sqrt();
                let dirb = [
                    ball[0] - car0.pos[0],
                    ball[1] - car0.pos[1],
                    ball[2] - car0.pos[2],
                ];
                let n = dirb.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
                let cos = (car0.vel[0] * dirb[0] + car0.vel[1] * dirb[1] + car0.vel[2] * dirb[2])
                    / (n * speed.max(1.0));
                st.boost_on += u64::from(ctl.boost);
                if ctl.boost && car0.boost <= 0.0 {
                    st.boost_on_while_empty += 1;
                }
                if ctl.boost && car0.boost > 0.0 {
                    st.boost_on_effective += 1;
                    st.eff_secs += dt;
                    if car0.on_ground {
                        st.eff_ground += dt;
                    } else {
                        st.eff_air += dt;
                    }
                    if speed >= SUPERSONIC {
                        st.eff_supersonic += dt;
                    }
                    if cos > 0.5 {
                        st.eff_toward += dt;
                    } else {
                        st.eff_not_toward += dt;
                    }
                    let k = if bd_xy < 1000.0 {
                        0
                    } else if bd_xy < FAR {
                        1
                    } else {
                        2
                    };
                    st.eff_dist[k] += dt;
                }
                // pastille active la plus proche
                let nearest = |big_only: bool| {
                    s0.pads
                        .iter()
                        .filter(|p| p.active && (!big_only || p.big))
                        .map(|p| dist_xy(car0.pos, p.pos))
                        .fold(f32::INFINITY, f32::min)
                };
                if car0.boost < 0.5 {
                    let (d, db) = (nearest(false), nearest(true));
                    if d.is_finite() {
                        st.empty_nearest_pad_sum += f64::from(d);
                        st.empty_nearest_pad_n += 1;
                        st.empty_nearest_big_sum += f64::from(db.min(20000.0));
                    }
                }
                let far_all = bd_xy > FAR;
                st.far_all += u64::from(far_all);
                // conditions exactes des deux essais (état après la décision, comme l'env)
                let ball1 = s1.ball.pos;
                let cond = !env.in_kickoff()
                    && c1.boost < rl_env::EMPTY_BOOST_RAMP
                    && dist_xy(c1.pos, ball1) > FAR;
                if cond {
                    st.cond += 1;
                    st.cond_empty05 += u64::from(c1.boost < 0.5);
                    let dirn = {
                        let d = [
                            ball1[0] - c1.pos[0],
                            ball1[1] - c1.pos[1],
                            ball1[2] - c1.pos[2],
                        ];
                        let n = d.iter().map(|v| v * v).sum::<f32>().sqrt().max(1.0);
                        [d[0] / n, d[1] / n, d[2] / n]
                    };
                    let toward = c1.vel[0] * dirn[0] + c1.vel[1] * dirn[1] + c1.vel[2] * dirn[2];
                    st.cond_toward_neg += u64::from(toward < 0.0);
                    let d = s1
                        .pads
                        .iter()
                        .filter(|p| p.active)
                        .map(|p| dist_xy(c1.pos, p.pos))
                        .fold(f32::INFINITY, f32::min);
                    if d.is_finite() {
                        st.cond_nearest_pad_sum += f64::from(d);
                        st.cond_pad_within_1500 += u64::from(d < 1500.0);
                    }
                }
                // politique
                let ent: f64 = -probs
                    .iter()
                    .map(|&p| {
                        if p > 0.0 {
                            f64::from(p) * f64::from(p).ln()
                        } else {
                            0.0
                        }
                    })
                    .sum::<f64>();
                let pb: f64 = probs
                    .iter()
                    .zip(&n_boost_actions)
                    .filter(|(_, b)| **b)
                    .map(|(p, _)| f64::from(*p))
                    .sum();
                for (m, p) in st.pmean.iter_mut().zip(&probs) {
                    *m += f64::from(*p);
                }
                if car0.boost < 0.5 {
                    st.ent_empty.0 += ent;
                    st.ent_empty.1 += 1;
                    st.pboost_empty += pb;
                } else {
                    st.ent_other.0 += ent;
                    st.ent_other.1 += 1;
                    st.pboost_other += pb;
                }
                // récompense par niveau de boost
                let k = match car0.boost {
                    b if b < 0.5 => 0,
                    b if b < 10.0 => 1,
                    b if b < 50.0 => 2,
                    _ => 3,
                };
                st.bins[k].add(dt, &parts, r.reward);
                if cond {
                    st.bin_cond.add(dt, &parts, r.reward);
                } else {
                    st.bin_not_cond.add(dt, &parts, r.reward);
                }
            }
            if r.terminated || r.truncated {
                if !kick_ep {
                    match r.outcome {
                        rl_env::Outcome::Goal => st.goals += 1,
                        rl_env::Outcome::OwnGoal => st.own_goals += 1,
                        _ => {}
                    }
                }
                break;
            }
            obs = env.observe();
        }
        let m = env.take_mechanics();
        if !kick_ep {
            st.mech_aerial += m.get(mechanics::Mechanic::AerialTouch);
            st.mech_touch += m.get(mechanics::Mechanic::Touch);
        }
        st.hits += env.take_boost_report().hits;
    }
    Ok(st)
}

fn pct(a: u64, b: u64) -> f64 {
    100.0 * a as f64 / b.max(1) as f64
}

fn top_actions(st: &Stats) -> Vec<Value> {
    let table = ActionTable::rlgym();
    let mut idx: Vec<usize> = (0..st.pmean.len()).collect();
    idx.sort_by(|&a, &b| st.pmean[b].total_cmp(&st.pmean[a]));
    idx.into_iter()
        .take(12)
        .map(|i| {
            let c = table.get(i);
            json!({"action": i, "p": st.pmean[i] / st.decisions.max(1) as f64,
                   "gaz": c.throttle, "direction": c.steer, "tangage": c.pitch, "roulis": c.roll,
                   "saut": c.jump, "boost": c.boost, "frein_a_main": c.handbrake})
        })
        .collect()
}

fn report(st: &Stats, cfg: &EnvConfig, greedy: bool) -> Value {
    let d = st.decisions;
    let per_min = |x: u64| 60.0 * x as f64 / st.secs.max(1e-9);
    let out_dims: Vec<Value> = (0..OBS_DIM)
        .filter(|&i| st.obs_max[i] > 1.5 || st.obs_min[i] < -1.5)
        .map(|i| json!({"dim": i, "min": st.obs_min[i], "max": st.obs_max[i]}))
        .collect();
    let mean = |s: f64, n: u64| s / n.max(1) as f64;
    json!({
        "config": {"stage": 6, "tick_skip": cfg.tick_skip, "greedy": greedy,
                   "empty_boost_penalty": cfg.empty_boost_penalty,
                   "approach_clamp_empty": cfg.approach_clamp_empty,
                   "boost_reward": cfg.boost_reward},
        "episodes": st.episodes, "episodes_coup_d_envoi": st.kickoff_episodes,
        "buts_marques": st.goals, "buts_contre_son_camp": st.own_goals,
        "decisions_hors_kickoff": d, "secondes_de_jeu": st.secs,
        "boost": {
            "moyen": mean(st.boost_sum, d),
            "vide_lt_0.5_pct": pct(st.empty05, d),
            "lt_10_pct": pct(st.below10, d),
            "ramassages_gros_par_min": per_min(st.pickups_big),
            "ramassages_petits_par_min": per_min(st.pickups_small),
            "decisions_par_ramassage": d as f64 / (st.pickups_big + st.pickups_small).max(1) as f64,
        },
        "bouton_boost": {
            "decisions_boost_1_pct": pct(st.boost_on, d),
            "dont_a_vide_pct": pct(st.boost_on_while_empty, st.boost_on),
            "effectif_pct_decisions": pct(st.boost_on_effective, d),
            "secondes_brulees_par_min": 60.0 * st.eff_secs / st.secs.max(1e-9),
            "part_au_sol_pct": 100.0 * st.eff_ground / st.eff_secs.max(1e-9),
            "part_en_l_air_pct": 100.0 * st.eff_air / st.eff_secs.max(1e-9),
            "part_deja_supersonique_pct": 100.0 * st.eff_supersonic / st.eff_secs.max(1e-9),
            "part_vers_la_balle_pct": 100.0 * st.eff_toward / st.eff_secs.max(1e-9),
            "part_pas_vers_la_balle_pct": 100.0 * st.eff_not_toward / st.eff_secs.max(1e-9),
            "part_balle_lt_1000_pct": 100.0 * st.eff_dist[0] / st.eff_secs.max(1e-9),
            "part_balle_1000_2500_pct": 100.0 * st.eff_dist[1] / st.eff_secs.max(1e-9),
            "part_balle_gt_2500_pct": 100.0 * st.eff_dist[2] / st.eff_secs.max(1e-9),
        },
        "plein": {"pleins_vides": st.tanks, "duree_moyenne_s_de_80_a_0": mean(st.tank_secs, st.tanks)},
        "pastilles": {
            "passees_sans_prise_petites": st.pass_total[0], "passees_sans_prise_grosses": st.pass_total[1],
            "frolees_le_300_petites": st.pass_close[0], "frolees_le_300_grosses": st.pass_close[1],
            "passees_boost_lt_10_petites": st.pass_while_below10[0],
            "passees_boost_lt_10_grosses": st.pass_while_below10[1],
            "frolees_le_300_boost_lt_10_petites": st.pass_close_while_below10[0],
            "frolees_le_300_boost_lt_10_grosses": st.pass_close_while_below10[1],
            "dist_pastille_active_proche_a_vide_uu": mean(st.empty_nearest_pad_sum, st.empty_nearest_pad_n),
            "dist_grosse_pastille_active_proche_a_vide_uu": mean(st.empty_nearest_big_sum, st.empty_nearest_pad_n),
        },
        "conditions_des_essais": {
            "boost_lt_10_et_balle_gt_2500_hors_kickoff_pct": pct(st.cond, d),
            "balle_gt_2500_pct": pct(st.far_all, d),
            "dont_boost_lt_0.5_pct": pct(st.cond_empty05, st.cond),
            "dont_vitesse_vers_la_balle_negative_pct": pct(st.cond_toward_neg, st.cond),
            "dont_pastille_active_a_moins_de_1500_pct": pct(st.cond_pad_within_1500, st.cond),
            "dist_pastille_active_proche_moy_uu": mean(st.cond_nearest_pad_sum, st.cond),
        },
        "jeu": {
            "dist_balle_moy_uu": mean(st.ball_dist_sum, d),
            "plus_proche_de_la_balle_que_l_adversaire_pct": pct(st.closer_to_ball, d),
            "aerial_touch_par_episode": st.mech_aerial as f64 / (st.episodes - st.kickoff_episodes).max(1) as f64,
            "aerial_touch_total": st.mech_aerial, "toucher_total": st.mech_touch,
        },
        "politique": {
            "entropie_moy_a_vide": mean(st.ent_empty.0, st.ent_empty.1),
            "entropie_moy_hors_vide": mean(st.ent_other.0, st.ent_other.1),
            "masse_actions_boost_a_vide": mean(st.pboost_empty, st.ent_empty.1),
            "masse_actions_boost_hors_vide": mean(st.pboost_other, st.ent_other.1),
        },
        "actions_les_plus_probables": top_actions(st),
        "recompense_par_s_selon_boost": {
            "vide_lt_0.5": st.bins[0].json(), "0.5_a_10": st.bins[1].json(),
            "10_a_50": st.bins[2].json(), "ge_50": st.bins[3].json(),
            "condition_essais": st.bin_cond.json(), "hors_condition": st.bin_not_cond.json(),
        },
        "observations": {
            "ecart_max_obs_boost_vs_boost_div_100": st.obs_boost_err,
            "pastilles_obs_hors_0_1": st.obs_pad_out_of_range,
            "dims_hors_1.5": out_dims,
            "boost_obs_max": st.obs_max[OBS_DIM_V1 - 3], "boost_obs_min": st.obs_min[OBS_DIM_V1 - 3],
        },
    })
}

/// Résultat d'un duel : buts de A, buts de B, épisodes.
pub struct Duel {
    pub goals_a: u64,
    pub goals_b: u64,
    pub episodes: u64,
}

/// Duel A contre B, `episodes` mini-matchs (400 décisions max, fin au but), côtés échangés à moitié, sans coup
/// d'envoi (chaque épisode joue la phase de match). Politiques échantillonnées comme à l'entraînement.
pub fn duel(
    a: &Policy,
    b: &Policy,
    cfg: &EnvConfig,
    episodes: u64,
    seed: u64,
    greedy: bool,
) -> Result<Duel, String> {
    let cfg = EnvConfig {
        kickoff_prob: 0.0,
        opponent: Opponent::SelfPlay,
        ..cfg.clone()
    };
    let mut env = Env::new(cfg, seed).map_err(|e| e.to_string())?;
    let mut rng = Rng::new(seed ^ 0xd0e1);
    let mut d = Duel {
        goals_a: 0,
        goals_b: 0,
        episodes,
    };
    for ep in 0..episodes {
        let a_blue = ep % 2 == 0;
        let (blue, orange) = if a_blue { (a, b) } else { (b, a) };
        let mut obs = env.reset();
        loop {
            let (x, _) = pick(blue, &obs, greedy, &mut rng);
            let o = env.observe_opponent();
            let (y, _) = pick(orange, &o, greedy, &mut rng);
            let r = env.step_vs(x, Some(y));
            if r.terminated || r.truncated {
                match r.outcome {
                    rl_env::Outcome::Goal => {
                        if a_blue {
                            d.goals_a += 1;
                        } else {
                            d.goals_b += 1;
                        }
                    }
                    rl_env::Outcome::OwnGoal => {
                        if a_blue {
                            d.goals_b += 1;
                        } else {
                            d.goals_a += 1;
                        }
                    }
                    _ => {}
                }
                break;
            }
            obs = env.observe();
        }
    }
    Ok(d)
}

/// Point d'entrée de `learner --measure`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    policy: &Path,
    vs: Option<&Path>,
    episodes: u64,
    seed: u64,
    stage: u32,
    tick_skip: u32,
    greedy: bool,
    json_out: Option<&Path>,
) -> Result<(), String> {
    rl_env::init_meshes_from_env().map_err(|e| e.to_string())?;
    let load = |p: &Path| Policy::load(p).map_err(|e| format!("{}: {e}", p.display()));
    let pol = load(policy)?;
    let cfg = match_config(stage, tick_skip);
    let st = run_diagnostic(&pol, &cfg, episodes, seed, greedy)?;
    let mut rep = report(&st, &cfg, greedy);
    if let Some(v) = vs {
        let other = load(v)?;
        let d = duel(&pol, &other, &cfg, episodes, seed ^ 0xabcd, greedy)?;
        let n = (d.goals_a + d.goals_b).max(1) as f64;
        let p = d.goals_a as f64 / n;
        rep["duel"] = json!({
            "episodes": d.episodes, "buts_A": d.goals_a, "buts_B": d.goals_b,
            "part_de_buts_A": p, "ecart_type": (p * (1.0 - p) / n).sqrt(),
        });
    }
    let text = serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?;
    println!("{text}");
    if let Some(p) = json_out {
        std::fs::write(p, text).map_err(|e| e.to_string())?;
    }
    Ok(())
}
