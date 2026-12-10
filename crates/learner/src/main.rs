//! Entraînement PPO H24 : curriculum, checkpoints périodiques, reprise, `/metrics`, pause Jellyfin.
//!
//! learner --eval-kickoff N --policy policy.safetensors [--idle] : évalue les coups d'envoi (voir `eval.rs`).
//! learner --vs-humain --policy p.safetensors [--episodes N] [--greedy] [--max-steps N] [--boost-prob p] [--noise p] [--defend] [--bot idle|charger] [--json f] :
//! duel contre l'adversaire scripté « humain simple » (voir `humain.rs`).
//! learner --measure --policy policy.safetensors [--episodes N] [--seed S] [--vs B.safetensors] [--json f] : diagnostic
//! du boost et duel (voir `measure.rs`, `docs/diagnostic-boost.md`).
//! learner [--minutes M] [--envs N] [--threads T] [--out DIR] [--metrics ADDR] [--resume]
//!         [--checkpoint-minutes N] [--stage S] [--init-actor policy.safetensors [--critic-warmup N]]
//!         [--elo-minutes N] [--pool-every N] [--drill-prob P] [--tick-skip 4|8]
//! `--tick-skip N` (ou `TICK_SKIP`) : ticks par décision, 8 = 15 Hz (défaut), 4 = 30 Hz ; γ, λ, horizon, minibatch et les
//! récompenses denses en suivent (`docs/trente-hz.md`). Reprise d'un état à un autre rythme : sauvegarde `pre-tickskip-*`.
//! `--boost-reward C` (ou `BOOST_REWARD`) : prime de ramassage de boost aux paliers 5/6 (0,2 par défaut, 0 = coupée) ;
//! `--fixed-boost` : boost de départ fixe (33) au lieu d'aléatoire (`docs/observation.md`).
//! `--drill-weights label=poids,…` (ou `DRILL_WEIGHTS`) règle le tirage des drills ; `--drill-clips` (ou
//! `DRILL_CLIPS=1`) garde les clips des drills de dribble (voir `docs/drills.md`).
//! `--drill-prob P` (ou `DRILL_PROB`) : part des épisodes en drill de mécaniques (0 = coupé, défaut ; 0,3 conseillé).
//! `--minutes 0` = sans limite (mode cluster). `--stage S` fige le palier (pas de promotion automatique).
//! Variables : `JELLYFIN_URL`, `JELLYFIN_API_KEY` (pause D6, désactivée sans clé), `JELLYFIN_RESUME_MINUTES`
//! (défaut 10), `JELLYFIN_POLL_SECONDS` (défaut 30). SIGTERM/SIGINT : checkpoint final puis sortie.
//! Détecteur de mécaniques : règles strictes v2 par défaut ; `--detector-v1` (ou `DETECTOR_V1=1`) garde les règles
//! d'origine. Au premier démarrage v2, l'anneau de clips est vidé une fois (marqueur `clips/detecteur-v2`).
//! Clips : une mécanique reconnue en match enregistre un clip rejouable dans `<out>/clips` (anneau borné :
//! `--clips-max N` (200), `--clips-mb M` (200), `--clips-top N` (10 meilleurs gardés à part) ; `--no-clips` pour couper), servi par `GET /clips` et `GET /clips/<id>`.
//! Le dossier `--out` reçoit `checkpoint.mpk`, `policy.safetensors`, `stage`, `opponent-obs-v2`, `explore.json`,
//! `elo.json`, `pool/` (anciennes politiques du self-play) et `refs/` (références d'Elo : `docs/self-play.md`). Le serveur
//! `--metrics` sert aussi en lecture seule `GET /policy.safetensors` et `GET /policy.json` (palier, taille, date).
//! Reprise d'un checkpoint sans `opponent-obs-v2` (entraîné avant la correction de l'ordre des voitures) : les poids
//! d'entrée du bloc adversaire sont remis à zéro une fois (voir `docs/curriculum.md`).
//! Points de restauration (`best-stage-N/`, `last-start/`, fichier `restore-from`) : voir `best.rs` et
//! `docs/exploration.md`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use learner::best::{self, Best, OPPONENT_OBS_MARKER};
use learner::clips::{ClipStore, DEFAULT_MAX_CLIPS, DEFAULT_TOP};
use learner::curriculum::{Curriculum, IterResult, Move};
use learner::elo;
use learner::explore::{Explore, ExploreConfig, Guard, GuardEvent};
use learner::jellyfin::Jellyfin;
use learner::metrics::{Metrics, serve_with_dir};
use learner::pause::PauseGate;
use learner::pool::Pool;
use learner::ppo::{PpoConfig, Trainer};
use rl_env::EnvConfig;

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter()
        .position(|x| x == name)
        .and_then(|i| a.get(i + 1).cloned())
}

fn env_num(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

/// Surveille Jellyfin dans un thread ; `None` si la pause est désactivée (pas de clé).
fn spawn_watcher() -> Option<Arc<AtomicBool>> {
    let jf = match Jellyfin::from_env()? {
        Ok(j) => j,
        Err(e) => {
            eprintln!("pause Jellyfin désactivée : {e}");
            return None;
        }
    };
    let playing = Arc::new(AtomicBool::new(false));
    let flag = playing.clone();
    let every = Duration::from_secs(env_num("JELLYFIN_POLL_SECONDS", 30).max(5));
    std::thread::Builder::new()
        .name("jellyfin".into())
        .spawn(move || {
            let mut last_err = String::new();
            loop {
                match jf.video_playing() {
                    Ok(p) => {
                        flag.store(p, Ordering::Relaxed);
                        last_err.clear();
                    }
                    Err(e) => {
                        // Erreur = pas de lecture connue ; on ne journalise que les changements.
                        flag.store(false, Ordering::Relaxed);
                        if e != last_err {
                            eprintln!("jellyfin injoignable : {e}");
                            last_err = e;
                        }
                    }
                }
                std::thread::sleep(every);
            }
        })
        .ok()?;
    eprintln!(
        "pause Jellyfin active (sondage toutes les {}s)",
        every.as_secs()
    );
    Some(playing)
}

fn fmt_ref(r: Option<(f64, f64)>) -> String {
    r.map_or("—".into(), |(p, e)| {
        format!("{:.0} % → {e:.0}", 100.0 * p)
    })
}

/// Palier courant du curriculum (peut avoir changé après la mesure d'Elo).
fn tr_stage_now(c: &Mutex<Curriculum>, fallback: u32) -> u32 {
    c.lock().map_or(fallback, |c| c.stage())
}

struct Saver<'a> {
    tr: &'a Trainer,
    out: &'a Path,
    curriculum: &'a Mutex<Curriculum>,
    metrics: &'a Mutex<Metrics>,
    last: Instant,
}

impl Saver<'_> {
    fn save(&mut self) {
        let ok = self
            .tr
            .save_checkpoint(&self.out.join("checkpoint"))
            .is_ok()
            && self.tr.export(&self.out.join("policy.safetensors")).is_ok()
            && self
                .curriculum
                .lock()
                .is_ok_and(|c| c.save(self.out).is_ok())
            && self.tr.explore.save(self.out).is_ok()
            && std::fs::write(self.out.join(OPPONENT_OBS_MARKER), "1\n").is_ok()
            && std::fs::write(
                self.out.join(best::TICK_SKIP_FILE),
                format!("{}\n", self.tr.tick_skip),
            )
            .is_ok();
        if let Ok(mut m) = self.metrics.lock() {
            if ok {
                m.checkpoints_ok += 1;
            } else {
                m.checkpoints_error += 1;
            }
        }
        if ok {
            self.last = Instant::now();
        } else {
            eprintln!("checkpoint en échec");
        }
    }
}

/// Rythme de décision demandé : `--tick-skip N` ou `$TICK_SKIP` (ticks de simulation à 120 Hz par décision) ; 8 par
/// défaut (15 Hz), 4 = 30 Hz. Seules ces deux valeurs sont acceptées (ce sont celles que sait jouer le client).
fn tick_skip_arg() -> u32 {
    let v = arg("--tick-skip").or_else(|| std::env::var("TICK_SKIP").ok());
    match v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => 8,
        Some(s) => match s.parse::<u32>() {
            Ok(t @ (4 | 8)) => t,
            _ => {
                eprintln!("--tick-skip / TICK_SKIP : « {s} » refusé (4 = 30 Hz ou 8 = 15 Hz)");
                std::process::exit(2);
            }
        },
    }
}

fn main() {
    if let Some(n) = arg("--eval-kickoff") {
        let policy = arg("--policy").unwrap_or_else(|| "runs/latest/policy.safetensors".into());
        let idle = std::env::args().any(|a| a == "--idle");
        let ts = tick_skip_arg();
        if let Err(e) = learner::eval::run(Path::new(&policy), n.parse().unwrap_or(40), idle, ts) {
            eprintln!("{e}");
            std::process::exit(2);
        }
        return;
    }
    if std::env::args().any(|a| a == "--vs-humain") {
        let policy = arg("--policy").unwrap_or_else(|| "runs/latest/policy.safetensors".into());
        let num = |f: &str, d: u64| arg(f).and_then(|s| s.parse().ok()).unwrap_or(d);
        let fl = |f: &str, d: f32| arg(f).and_then(|s| s.parse().ok()).unwrap_or(d);
        let human = learner::humain::HumanCfg {
            boost_prob: fl("--boost-prob", 0.25),
            noise: fl("--noise", 0.08),
            defend: std::env::args().any(|a| a == "--defend"),
            ..Default::default()
        };
        let json = arg("--json");
        let r = learner::humain::run(
            Path::new(&policy),
            num("--episodes", 400),
            num("--seed", 1),
            arg("--stage").and_then(|s| s.parse().ok()).unwrap_or(6),
            tick_skip_arg(),
            std::env::args().any(|a| a == "--greedy"),
            num("--max-steps", 400) as u32,
            human,
            arg("--bot").as_deref().unwrap_or("policy"),
            json.as_deref().map(Path::new),
        );
        if let Err(e) = r {
            eprintln!("{e}");
            std::process::exit(2);
        }
        return;
    }
    if std::env::args().any(|a| a == "--measure") {
        let policy = arg("--policy").unwrap_or_else(|| "runs/latest/policy.safetensors".into());
        let vs = arg("--vs");
        let num = |f: &str, d: u64| arg(f).and_then(|s| s.parse().ok()).unwrap_or(d);
        let stage = arg("--stage").and_then(|s| s.parse().ok()).unwrap_or(6);
        let json = arg("--json");
        let r = learner::measure::run(
            Path::new(&policy),
            vs.as_deref().map(Path::new),
            num("--episodes", 400),
            num("--seed", 1),
            stage,
            tick_skip_arg(),
            std::env::args().any(|a| a == "--greedy"),
            json.as_deref().map(Path::new),
        );
        if let Err(e) = r {
            eprintln!("{e}");
            std::process::exit(2);
        }
        return;
    }
    let minutes: f64 = arg("--minutes").and_then(|s| s.parse().ok()).unwrap_or(5.0);
    let ckpt_every = Duration::from_secs_f64(
        arg("--checkpoint-minutes")
            .and_then(|s| s.parse().ok())
            .unwrap_or(5.0f64)
            * 60.0,
    );
    let tick_skip = tick_skip_arg();
    // γ, λ, horizon et minibatch suivent le rythme de décision (même horizon en secondes de jeu).
    let mut cfg = PpoConfig::for_tick_skip(tick_skip);
    // Réglages PPO / exploration : flag ou variable d'env (défauts = comportement historique). Voir docs/exploration.md.
    // `--minibatch` est donné à 15 Hz et mis à l'échelle par `for_tick_skip`.
    let num = |flag: &str, var: &str| -> Option<f64> {
        arg(flag)
            .or_else(|| std::env::var(var).ok())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
    };
    if let Some(n) = num("--minibatch", "PPO_MINIBATCH").filter(|n| *n >= 1.0) {
        let r = f64::from(tick_skip.max(1)) / f64::from(rl_env::REF_TICK_SKIP);
        cfg.minibatch = ((n / r).round() as usize).max(1);
    }
    if let Some(n) = num("--epochs", "PPO_EPOCHS").filter(|n| *n >= 1.0) {
        cfg.epochs = n as usize;
    }
    if let Some(c) = num("--clip", "PPO_CLIP").filter(|c| *c > 0.0) {
        cfg.clip = c as f32;
    }
    let explore_cfg = {
        let d = ExploreConfig::default();
        ExploreConfig {
            lr0: num("--lr0", "LR0").filter(|v| *v > 0.0).unwrap_or(d.lr0),
            lr_min: num("--lr-min", "LR_MIN")
                .filter(|v| *v >= 0.0)
                .unwrap_or(d.lr_min),
            kl_max: num("--kl-max", "KL_MAX")
                .filter(|v| *v > 0.0)
                .unwrap_or(d.kl_max),
            ent_min: num("--ent-min", "ENT_MIN")
                .filter(|v| *v >= 0.0)
                .unwrap_or(d.ent_min),
            ent_gain_up: num("--ent-gain-up", "ENT_GAIN_UP")
                .filter(|v| *v >= 0.0)
                .unwrap_or(d.ent_gain_up),
            ent_gain_down: num("--ent-gain-down", "ENT_GAIN_DOWN")
                .filter(|v| *v >= 0.0)
                .unwrap_or(d.ent_gain_down),
            ent_ema_iters: num("--ent-ema", "ENT_EMA_ITERS")
                .filter(|v| *v >= 0.0)
                .map_or(0, |v| v as u32),
        }
    };
    eprintln!(
        "PPO : minibatch {}, {} époques, clip {}, {:?}",
        cfg.minibatch, cfg.epochs, cfg.clip, explore_cfg
    );
    if let Some(n) = arg("--envs").and_then(|s| s.parse().ok()) {
        cfg.n_envs = n;
    }
    if let Some(n) = arg("--threads").and_then(|s| s.parse().ok()) {
        cfg.threads = n;
    }
    let out = PathBuf::from(arg("--out").unwrap_or_else(|| "runs/latest".into()));
    std::fs::create_dir_all(&out).expect("dossier de sortie");
    let resume = std::env::args().any(|a| a == "--resume");
    match best::apply_restore(&out) {
        Ok(Some(src)) => eprintln!("état restauré depuis {}", src.display()),
        Ok(None) => {}
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
    let pinned: Option<u32> = arg("--stage").and_then(|s| s.parse().ok());
    let curriculum = Mutex::new(match pinned {
        Some(s) => {
            let mut c = Curriculum::new(s);
            if resume {
                c.elo = learner::elo::EloState::load(&out);
            }
            c
        }
        None if resume => Curriculum::load(&out),
        None => Curriculum::new(0),
    });
    let stage = curriculum.lock().map(|c| c.stage()).unwrap_or(0);

    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, stop.clone()).expect("signal");
    }
    let metrics = Arc::new(Mutex::new(Metrics {
        curriculum_stage: stage,
        ..Metrics::default()
    }));
    if let Some(addr) = arg("--metrics") {
        match serve_with_dir(&addr, metrics.clone(), Some(out.clone())) {
            Ok(a) => eprintln!("metrics sur http://{a}/metrics"),
            Err(e) => eprintln!("metrics indisponibles : {e}"),
        }
    }
    let watcher = spawn_watcher();
    let mut gate = PauseGate::new(Duration::from_secs(
        env_num("JELLYFIN_RESUME_MINUTES", 10) * 60,
    ));

    // `--kickoff-prob P` : surcharge la part de coups d'envoi aux paliers 5/6 (0 = témoin sans kickoff).
    let kp: Option<f32> = arg("--kickoff-prob").and_then(|s| s.parse().ok());
    // `--drill-prob P` (ou DRILL_PROB) : part des épisodes en drill de mécaniques (défaut 0 = désactivé ;
    // 0,3 conseillé). Voir docs/drills.md.
    let drill_prob: f32 = arg("--drill-prob")
        .or_else(|| std::env::var("DRILL_PROB").ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0f32)
        .clamp(0.0, 0.9);
    // `--boost-reward C` (ou BOOST_REWARD) : poids de la prime de ramassage de boost (défaut : celui des paliers 5/6,
    // 0 = coupée) ; `--fixed-boost` : boost de départ fixe (33) au lieu d'aléatoire. Voir docs/observation.md.
    let boost_reward: Option<f32> = arg("--boost-reward")
        .or_else(|| std::env::var("BOOST_REWARD").ok())
        .and_then(|s| s.parse().ok())
        .map(|c: f32| c.clamp(0.0, 1.0));
    // `--ball-goal-reward W` (ou BALL_GOAL_REWARD) : récompense dense de vitesse de balle vers le but adverse ;
    // `--hit-speed-reward W` (ou HIT_SPEED_REWARD) : gain de vitesse vers le but au toucher. 0 = coupées (défaut),
    // seulement aux paliers de match (≥ 2). Voir docs/rewards.md.
    let coef = |flag: &str, var: &str| -> f32 {
        arg(flag)
            .or_else(|| std::env::var(var).ok())
            .and_then(|s| s.parse().ok())
            .map_or(0.0, |c: f32| c.clamp(0.0, 1.0))
    };
    let ball_goal_reward = coef("--ball-goal-reward", "BALL_GOAL_REWARD");
    let hit_speed_reward = coef("--hit-speed-reward", "HIT_SPEED_REWARD");
    // `--empty-boost-penalty P` (ou EMPTY_BOOST_PENALTY) : pénalité par décision à vide quand la balle est loin
    // (défaut : celui des paliers 5/6, 0 = coupée). Voir docs/rewards.md.
    let empty_boost_penalty: Option<f32> = arg("--empty-boost-penalty")
        .or_else(|| std::env::var("EMPTY_BOOST_PENALTY").ok())
        .and_then(|s| s.parse().ok())
        .map(|c: f32| c.clamp(0.0, 0.05));
    // `--approach-clamp-empty` (ou APPROACH_CLAMP_EMPTY=1) : à vide et balle loin, prime d'approche bornée à ≥ 0
    // (défaut : désactivé). Voir docs/rewards.md.
    let approach_clamp_empty = std::env::args().any(|a| a == "--approach-clamp-empty")
        || std::env::var("APPROACH_CLAMP_EMPTY").is_ok_and(|v| v == "1");
    // `--drill-curriculum` (ou DRILL_CURRICULUM=1) : niveau de difficulté automatique par drill dur
    // (`scenarios::CURRICULUM`), persisté dans `<out>/drill_levels.json`. Voir docs/drills.md.
    let drill_curriculum = std::env::args().any(|a| a == "--drill-curriculum")
        || std::env::var("DRILL_CURRICULUM").is_ok_and(|v| v == "1");
    let drill_levels = std::sync::Arc::new(scenarios::DrillLevels::default());
    // `--drill-up-rate` / `--drill-down-rate` / `--drill-min-episodes` (ou DRILL_UP_RATE, DRILL_DOWN_RATE,
    // DRILL_MIN_EPISODES) : seuils du curriculum (défauts 0,5 / 0,15 / 100 ; prod conseillée 0,30 / 0,10 / 200).
    let drill_thresholds = {
        let d = learner::drill_curriculum::DrillThresholds::default();
        learner::drill_curriculum::DrillThresholds {
            up_rate: num("--drill-up-rate", "DRILL_UP_RATE").unwrap_or(d.up_rate),
            down_rate: num("--drill-down-rate", "DRILL_DOWN_RATE").unwrap_or(d.down_rate),
            min_episodes: num("--drill-min-episodes", "DRILL_MIN_EPISODES")
                .filter(|v| *v >= 1.0)
                .map_or(d.min_episodes, |v| v as u64),
        }
    };
    let mut drill_curr = drill_curriculum.then(|| {
        learner::drill_curriculum::DrillCurriculum::load_with(
            &out,
            drill_levels.clone(),
            drill_thresholds,
        )
    });
    // `--drill-level L` (ou DRILL_LEVEL) : fige tous les drills du curriculum au niveau L (0..1), sans curriculum
    // automatique ; sert aux essais (mesure au niveau 0) et à désamorcer un curriculum emballé.
    if let Some(l) = arg("--drill-level")
        .or_else(|| std::env::var("DRILL_LEVEL").ok())
        .and_then(|s| s.parse::<f32>().ok())
    {
        for d in scenarios::CURRICULUM {
            drill_levels.set(d, l);
        }
        drill_curr = None;
    }
    // Drills aériens (`aerial_touch`, `aerial_high`), tout coupé par défaut : `AERIAL_SUCCESS_BONUS` (bonus à la
    // première réussite, plafonné à 10 % d'un but), `AERIAL_END_ON_SUCCESS=1` (fin d'épisode à la réussite),
    // `AERIAL_SHAPING` (poids du shaping par potentiel), `AERIAL_EASY=1` (niveau 0 plus facile). Flags `--aerial-*`.
    let aerial_flag = |flag: &str, var: &str| -> bool {
        std::env::args().any(|a| a == flag) || std::env::var(var).is_ok_and(|v| v == "1")
    };
    let aerial = rl_env::AerialConfig {
        success_bonus: num("--aerial-success-bonus", "AERIAL_SUCCESS_BONUS")
            .map_or(0.0, |v| v.clamp(0.0, 10.0) as f32),
        end_on_success: aerial_flag("--aerial-end-on-success", "AERIAL_END_ON_SUCCESS"),
        easy: aerial_flag("--aerial-easy", "AERIAL_EASY"),
        shaping: num("--aerial-shaping", "AERIAL_SHAPING")
            .map_or(0.0, |v| v.clamp(0.0, 10.0) as f32),
        gamma: cfg.gamma,
    };
    scenarios::set_aerial_easy(aerial.easy);
    let fixed_boost = std::env::args().any(|a| a == "--fixed-boost");
    // `--drill-weights label=poids,…` (ou DRILL_WEIGHTS) : poids de tirage des drills, par-dessus les défauts
    // (`scenarios::Drill::DEFAULT_WEIGHTS`) ; ex. `dribble_turn=5,keeper=0`.
    let drill_weights = match arg("--drill-weights")
        .or_else(|| std::env::var("DRILL_WEIGHTS").ok())
        .map(|s| scenarios::parse_weights(&s))
        .transpose()
    {
        Ok(w) => w.unwrap_or(scenarios::Drill::DEFAULT_WEIGHTS),
        Err(e) => {
            eprintln!("--drill-weights : {e}");
            std::process::exit(2);
        }
    };
    // `--drill-clips` (ou DRILL_CLIPS=1) : enregistre aussi les clips des drills de dribble.
    let drill_clips = std::env::args().any(|a| a == "--drill-clips")
        || std::env::var("DRILL_CLIPS").is_ok_and(|v| v == "1");
    let ledger = std::sync::Arc::new(rl_env::BonusLedger::default());
    let want_clips = !std::env::args().any(|a| a == "--no-clips");
    // `--detector-v1` ou `DETECTOR_V1=1` : règles d'origine du détecteur de mécaniques (sinon v2, strictes).
    let detector_v1 = std::env::args().any(|a| a == "--detector-v1")
        || std::env::var("DETECTOR_V1").is_ok_and(|v| v == "1");
    // `--kickoff-clips` ou `KICKOFF_CLIPS=1` : garde aussi les clips de coups d'envoi (sinon seulement speed flip
    // et car pinch).
    let kickoff_clips = std::env::args().any(|a| a == "--kickoff-clips")
        || std::env::var("KICKOFF_CLIPS").is_ok_and(|v| v == "1");
    let mut clip_store = want_clips
        .then(|| {
            let max = arg("--clips-max")
                .and_then(|s| s.parse().ok())
                .unwrap_or(DEFAULT_MAX_CLIPS);
            let mb: u64 = arg("--clips-mb")
                .and_then(|s| s.parse().ok())
                .unwrap_or(200);
            let top = arg("--clips-top")
                .and_then(|s| s.parse().ok())
                .unwrap_or(DEFAULT_TOP);
            ClipStore::open_with(&out, max, mb * 1024 * 1024, !detector_v1, top)
                .inspect_err(|e| eprintln!("clips désactivés : {e}"))
                .ok()
        })
        .flatten();
    let record_clips = clip_store.is_some();
    let env_cfg = move |st: u32| {
        let c = EnvConfig::for_stage(st).with_tick_skip(tick_skip);
        EnvConfig {
            record_clips,
            detector_v1,
            kickoff_clips,
            drill_prob: if c.end_on_touch { 0.0 } else { drill_prob },
            drill_weights,
            drill_clips,
            aerial,
            drill_levels: drill_levels.clone(),
            bonus_ledger: ledger.clone(),
            boost_reward: boost_reward.map_or(c.boost_reward, |b| {
                if c.boost_reward > 0.0 { b } else { 0.0 }
            }),
            ball_goal_reward: if c.goal_reward > 0.0 {
                ball_goal_reward
            } else {
                0.0
            },
            hit_speed_reward: if c.goal_reward > 0.0 {
                hit_speed_reward
            } else {
                0.0
            },
            empty_boost_penalty: empty_boost_penalty.map_or(c.empty_boost_penalty, |p| {
                if c.empty_boost_penalty > 0.0 { p } else { 0.0 }
            }),
            approach_clamp_empty: approach_clamp_empty && c.empty_boost_penalty > 0.0,
            random_start_boost: c.random_start_boost && !fixed_boost,
            kickoff_prob: if c.kickoff_prob > 0.0 {
                kp.unwrap_or(c.kickoff_prob)
            } else {
                0.0
            },
            ..c
        }
    };
    let mut tr = Trainer::new(cfg, env_cfg(stage)).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    tr.explore.cfg = explore_cfg;
    let mut loaded = false;
    if resume {
        let ckpt = out.join("checkpoint");
        match tr.load_checkpoint(&ckpt) {
            Ok(()) => {
                eprintln!("reprise depuis {} (palier {stage})", ckpt.display());
                loaded = true;
                tr.explore = Explore::load_with(&out, explore_cfg);
                eprintln!(
                    "exploration : ent_coef {:.4}, {} pas cumulés, lr {:.2e}",
                    tr.explore.ent_coef,
                    tr.explore.steps,
                    tr.explore.lr()
                );
                if !out.join(OPPONENT_OBS_MARKER).exists() {
                    tr.reset_opponent_inputs();
                    eprintln!(
                        "checkpoint d'avant la correction de l'ordre des voitures : bloc adversaire remis à zéro"
                    );
                }
            }
            Err(e) => eprintln!("pas de reprise ({e}) : départ à neuf"),
        }
    }
    // Chirurgie des logits « jumeau sans boost » (BOOST_TWIN_GAP = écart de logit, absent = rien) : une fois par
    // état, marqueur `boost-twin-v1` dans `--out` (voir `docs/diagnostic-boost.md`).
    if loaded
        && let Some(gap) = std::env::var("BOOST_TWIN_GAP")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|g| g.is_finite() && *g >= 0.0)
        && !out.join("boost-twin-v1").exists()
    {
        match tr.boost_twin_surgery(gap) {
            Ok((a, b)) => {
                eprintln!("masse des actions sans boost : {a:.2e} → {b:.2e}");
                std::fs::write(out.join("boost-twin-v1"), format!("{gap}\n")).ok();
            }
            Err(e) => eprintln!("chirurgie jumeaux : {e}"),
        }
    }
    // Outil d'essai local : repartir de l'acteur d'une politique servie (critique neuf, échauffé d'abord).
    let mut warmup: usize = 0;
    if let Some(f) = arg("--init-actor") {
        match tr.load_actor(Path::new(&f)) {
            Ok(()) => {
                warmup = arg("--critic-warmup")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(300);
                tr.freeze_policy = warmup > 0;
                eprintln!(
                    "acteur chargé depuis {f} ; échauffement du critique : {warmup} itérations"
                );
            }
            Err(e) => {
                eprintln!("--init-actor : {e}");
                std::process::exit(2);
            }
        }
    }
    // Démonstrations (clonage de comportement mélangé à PPO, voir docs/demonstration.md) : `--demo-lambda L` (ou
    // DEMO_LAMBDA, 0 = désactivé, défaut), `--demo-decay-steps N` (30 M), `--demo-per-kind N` (150 séquences par
    // mécanique), `--demo-batch N` (128 par minibatch), `--demo-anchor A` (50 : poids de l'ancre KL sur les états de match, multiple de λ), `--demo-buffer N` (50 000 échantillons). À chaud : un fichier
    // `<out>/demo-off` coupe le clonage, `<out>/demo-lambda` (un nombre) remplace λ0.
    let demo_lambda: f32 = arg("--demo-lambda")
        .or_else(|| std::env::var("DEMO_LAMBDA").ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    tr.bc.lambda0 = demo_lambda;
    if let Some(n) = arg("--demo-decay-steps")
        .or_else(|| std::env::var("DEMO_DECAY_STEPS").ok())
        .and_then(|s| s.parse().ok())
    {
        tr.bc.decay_steps = n;
    }
    if let Some(a) = arg("--demo-anchor").and_then(|s| s.parse().ok()) {
        tr.bc.anchor = a;
    }
    if let Some(n) = arg("--demo-batch").and_then(|s| s.parse().ok()) {
        tr.bc.batch = n;
    }
    if demo_lambda > 0.0 {
        tr.set_reference();
        let per_kind = arg("--demo-per-kind")
            .and_then(|s| s.parse().ok())
            .unwrap_or(150);
        let cap = arg("--demo-buffer")
            .and_then(|s| s.parse().ok())
            .unwrap_or(50_000);
        let t = Instant::now();
        match rl_env::demo::build_pool(per_kind, 60, 0xDE40 ^ tr.cfg.seed, tick_skip) {
            Ok((demos, rep)) => {
                tr.demo = learner::ppo::DemoBuffer::new(tr.obs_dim(), cap);
                for d in &demos {
                    for (i, &a) in d.actions.iter().enumerate() {
                        tr.demo
                            .push(&d.obs[i * tr.obs_dim()..(i + 1) * tr.obs_dim()], a);
                    }
                }
                for (i, k) in rl_env::demo::DemoKind::ALL.iter().enumerate() {
                    eprintln!(
                        "démonstrations {} : {} séquences vérifiées sur {} essais, {} échantillons",
                        k.label(),
                        rep.kept[i],
                        rep.tried[i],
                        rep.samples[i]
                    );
                }
                eprintln!(
                    "démonstrations : {} échantillons en mémoire en {:.0} s ; λ0 {demo_lambda}, décroissance sur {} pas",
                    tr.demo.len(),
                    t.elapsed().as_secs_f64(),
                    tr.bc.decay_steps
                );
            }
            Err(e) => eprintln!("démonstrations : génération en échec ({e}), clonage coupé"),
        }
        if resume && let Ok(t) = std::fs::read_to_string(out.join("demo-steps")) {
            tr.bc_steps = t.trim().parse().unwrap_or(0);
        }
    }
    // Changement de rythme de décision depuis l'état relu (15 → 30 Hz ou retour) : sauvegarde automatique de l'état
    // d'avant (`pre-tickskip-<ancien>/`), mêmes poids, exploration et lr remis en adaptation, critique réchauffé, pool et
    // références d'Elo (jouées à l'ancien rythme) mises de côté. Voir `docs/trente-hz.md`.
    let prev_skip: u32 = std::fs::read_to_string(out.join(best::TICK_SKIP_FILE))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(8);
    if loaded && prev_skip != tick_skip {
        eprintln!(
            "changement de rythme : {} Hz → {} Hz (tick_skip {prev_skip} → {tick_skip})",
            120 / prev_skip,
            120 / tick_skip
        );
        tr.tick_skip = prev_skip;
        let saved = best::snapshot(&tr, &out, &format!("pre-tickskip-{prev_skip}"), stage, -1.0);
        tr.tick_skip = tick_skip;
        if let Err(e) = saved {
            eprintln!("sauvegarde avant bascule en échec ({e}) : bascule annulée");
            std::process::exit(2);
        }
        tr.explore.begin_adaptation();
        let tag = format!("{}hz", 120 / prev_skip);
        for name in ["pool", "refs"] {
            let from = out.join(name);
            let to = out.join(format!("{name}-{tag}"));
            if from.exists() && !to.exists() && std::fs::rename(&from, &to).is_err() {
                eprintln!("{name}/ : déplacement en échec, conservé");
            }
        }
        let elo_file = out.join("elo.json");
        if elo_file.exists() {
            let _ = std::fs::rename(&elo_file, out.join(format!("elo-{tag}.json")));
        }
        if let Ok(mut c) = curriculum.lock() {
            c.elo = learner::elo::EloState::default();
        }
        if warmup == 0 {
            warmup = arg("--critic-warmup")
                .and_then(|s| s.parse().ok())
                .unwrap_or(100);
            tr.freeze_policy = warmup > 0;
        }
        eprintln!(
            "adaptation : ent_coef {:.4}, lr ≤ {:.0e} pendant {} itérations, échauffement du critique {warmup} itérations",
            tr.explore.ent_coef,
            learner::explore::ADAPT_LR,
            learner::explore::ADAPT_ITERS
        );
    }
    // Points de restauration : l'état relu (avant toute itération) et, s'il n'y en a pas, le « meilleur » du palier.
    let mut best_by_stage = Best::load(&out);
    if loaded {
        let ok = best::snapshot(&tr, &out, best::LAST_START, stage, -1.0).is_ok()
            && (best::best_dir(&out, stage).exists()
                || best::snapshot(&tr, &out, &format!("best-stage-{stage}"), stage, -1.0).is_ok());
        if !ok {
            eprintln!("point de restauration au démarrage en échec");
        } else if best_by_stage.get(stage).is_none() {
            best_by_stage.record(stage, -1.0, 0);
        }
    }
    let mut guard = Guard::default();
    let mut backoffs = 0u64;
    // Pool d'anciennes politiques : rechargé du disque (il survit aux redémarrages, comme le checkpoint).
    tr.pool = Pool::load(&out.join("pool"), &tr.policy_snapshot(), &tr.plain_device());
    if let Some(n) = arg("--pool-every").and_then(|s| s.parse::<usize>().ok()) {
        tr.pool.every = n.max(1);
    }
    eprintln!(
        "palier de curriculum : {stage}, pool : {} anciens",
        tr.pool.len()
    );
    // Elo : première mesure dès qu'on est au palier 5 ou 6, puis toutes les `--elo-minutes` (30 par défaut).
    let elo_every = Duration::from_secs_f64(
        arg("--elo-minutes")
            .and_then(|s| s.parse().ok())
            .unwrap_or(30.0f64)
            * 60.0,
    );
    let mut elo_last: Option<Instant> = None;
    let (mut stage_up, mut stage_down) = (0u64, 0u64);
    let mut sp_goals = [[0u64; 2]; 2];

    let t0 = Instant::now();
    let limit = (minutes > 0.0).then(|| Duration::from_secs_f64(minutes * 60.0));
    let (mut steps, mut eps, mut touches) = (0u64, 0u64, 0u64);
    let mut mech_total = mechanics::Counts::default();
    let mut drill_total = rl_env::DrillReport::default();
    let mut boost_total = rl_env::BoostReport::default();
    let (mut goals, mut own_goals) = (0u64, 0u64);
    let (mut kick_won, mut kick_lost, mut kick_neutral) = (0u64, 0u64, 0u64);
    let mut it = 0;
    let mut clips_saved = 0u64;
    let mut saver_last = Instant::now();
    println!(
        "iter stage steps_total steps/s ep_reward ep_len touch_rate goal_rate goals own_goals entropy kl collect_s train_s kick_won kick_lost kick_neutral kick_t_s kick_speed ent_coef lr"
    );
    while !stop.load(Ordering::Relaxed) && limit.is_none_or(|l| t0.elapsed() < l) {
        // D6 : lecture vidéo en cours → checkpoint puis pause (CPU ≈ 0) jusqu'à N min après la fin.
        if let Some(playing) = &watcher {
            let was_paused = gate.paused();
            if gate.update(playing.load(Ordering::Relaxed), Instant::now()) {
                if !was_paused {
                    eprintln!("lecture vidéo détectée : checkpoint puis pause");
                    let mut s = Saver {
                        tr: &tr,
                        out: &out,
                        curriculum: &curriculum,
                        metrics: &metrics,
                        last: saver_last,
                    };
                    s.save();
                    saver_last = s.last;
                }
                if let Ok(mut m) = metrics.lock() {
                    m.paused = true;
                    m.pause_jellyfin = true;
                    m.checkpoint_age_seconds = saver_last.elapsed().as_secs_f64();
                }
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            if was_paused {
                eprintln!("plus de lecture depuis un moment : reprise");
                if let Ok(mut m) = metrics.lock() {
                    m.paused = false;
                    m.pause_jellyfin = false;
                }
            }
        }

        let ti = Instant::now();
        if demo_lambda > 0.0 {
            tr.bc.lambda0 = if out.join("demo-off").exists() {
                0.0
            } else {
                std::fs::read_to_string(out.join("demo-lambda"))
                    .ok()
                    .and_then(|t| t.trim().parse().ok())
                    .unwrap_or(demo_lambda)
            };
        }
        let s = tr.iteration();
        it += 1;
        if demo_lambda > 0.0 && it % 50 == 0 {
            let _ = std::fs::write(out.join("demo-steps"), tr.bc_steps.to_string());
        }
        if tr.freeze_policy && it >= warmup {
            tr.freeze_policy = false;
            eprintln!("échauffement du critique terminé");
        }
        let mut clips_new = 0;
        if let Some(store) = clip_store.as_mut() {
            for c in s.clips.iter().cloned() {
                match store.add(c, it as u64) {
                    Ok(Some(e)) => {
                        clips_new += 1;
                        eprintln!("clip {} ({} décisions, {:.1} s)", e.id, e.steps, e.seconds);
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("clip non écrit : {e}"),
                }
            }
        }
        clips_saved += clips_new;
        steps += s.steps;
        eps += s.episodes;
        touches += s.touches;
        goals += s.goals;
        own_goals += s.own_goals;
        kick_won += s.kick_won;
        kick_lost += s.kick_lost;
        kick_neutral += s.kick_neutral;
        let dt = ti.elapsed().as_secs_f64();
        let (cur_stage, promoted, goal_rate) = {
            let mut c = curriculum.lock().expect("curriculum");
            let p = if pinned.is_none() {
                c.observe(IterResult {
                    touch_rate: s.touch_rate,
                    goals: s.goals,
                    episodes: s.episodes,
                })
            } else {
                None
            };
            (c.stage(), p, c.goal_rate())
        };
        let mut promoted = promoted;
        if let Some(mv) = promoted {
            match mv {
                Move::Up(n) => {
                    stage_up += 1;
                    eprintln!("promotion : palier {n}");
                    if n == 6 {
                        // Référence figée « palier 5 » : la politique qui vient de le réussir.
                        let dir = elo::refs_dir(&out);
                        let ok = std::fs::create_dir_all(&dir).is_ok()
                            && Pool::write_net(
                                &tr.policy_snapshot(),
                                &dir.join("stage5.safetensors"),
                            )
                            .is_ok();
                        if ok && let Ok(mut c) = curriculum.lock() {
                            c.elo.rating_stage5 = None;
                        }
                    }
                }
                Move::Down(n) => {
                    stage_down += 1;
                    eprintln!("régression : palier {n} (taux de but effondré)");
                }
            }
            tr.set_env_config(&env_cfg(mv.stage()));
            guard.reset();
        }
        // Garde-fou d'exploration et meilleur état du palier (paliers 2 à 5, jugés sur le taux de but ; le palier 6
        // est jugé sur l'Elo, voir plus bas : son taux de but est symétrique).
        if (2..elo::SELFPLAY_STAGE).contains(&cur_stage) && promoted.is_none() {
            match guard.observe(s.goals, s.episodes, tr.explore.scale < 1.0) {
                Some(GuardEvent::BackOff { recent, reference }) => {
                    tr.explore.back_off();
                    backoffs += 1;
                    eprintln!(
                        "garde-fou : taux de but {recent:.2} < moitié de la référence {reference:.2} ; cible d'entropie × {:.2}, ent_coef {:.4}",
                        tr.explore.scale, tr.explore.ent_coef
                    );
                }
                Some(GuardEvent::Recover) => {
                    tr.explore.recover();
                    eprintln!(
                        "garde-fou : longue période saine, cible d'entropie × {:.2}",
                        tr.explore.scale
                    );
                }
                None => {}
            }
            if let Some(r) = guard.recent_rate()
                && best_by_stage.wants(cur_stage, r, it)
            {
                let name = format!("best-stage-{cur_stage}");
                match best::snapshot(&tr, &out, &name, cur_stage, r) {
                    Ok(_) => {
                        best_by_stage.record(cur_stage, r, it);
                        eprintln!(
                            "meilleur état du palier {cur_stage} : taux de but {r:.2} → {name}"
                        );
                    }
                    Err(e) => eprintln!("{name} : {e}"),
                }
            }
        }
        if cur_stage >= 5 && elo_last.is_none_or(|t| t.elapsed() >= elo_every) {
            let mut st = curriculum.lock().expect("curriculum").elo.clone();
            let best_before = st.best;
            let te = Instant::now();
            match elo::measure(
                &tr.policy_snapshot(),
                &mut st,
                &out,
                &tr.plain_device(),
                tick_skip,
            ) {
                Ok(rep) => {
                    let mv = {
                        let mut c = curriculum.lock().expect("curriculum");
                        c.elo = st.clone();
                        if pinned.is_none() {
                            c.after_elo()
                        } else {
                            None
                        }
                    };
                    eprintln!(
                        "elo {:.0} (lissé {:.0}, record {:.0}) : fonceur {}, palier 5 {}, ancien {} ; {:.0} s",
                        rep.elo,
                        st.ema.unwrap_or(rep.elo),
                        st.best,
                        fmt_ref(rep.per_ref[0]),
                        fmt_ref(rep.per_ref[1]),
                        fmt_ref(rep.per_ref[2]),
                        te.elapsed().as_secs_f64()
                    );
                    if let Ok(mut m) = metrics.lock() {
                        m.elo = st.ema.unwrap_or(rep.elo);
                        m.elo_best = st.best;
                        for (i, r) in rep.per_ref.iter().enumerate() {
                            (m.elo_winrate[i], m.elo_vs[i]) = r.unwrap_or((0.0, 0.0));
                        }
                        m.elo_matches_total += u64::from(rep.matches);
                    }
                    // Palier 6 : le « meilleur état » est celui du record d'Elo (taux de but inconnu : −1).
                    if cur_stage == elo::SELFPLAY_STAGE && st.best > best_before {
                        let name = format!("best-stage-{cur_stage}");
                        match best::snapshot(&tr, &out, &name, cur_stage, -1.0) {
                            Ok(_) => eprintln!(
                                "meilleur état du palier {cur_stage} : Elo {:.0} → {name}",
                                st.best
                            ),
                            Err(e) => eprintln!("{name} : {e}"),
                        }
                    }
                    if let Some(mv) = mv {
                        stage_down += 1;
                        guard.reset();
                        eprintln!(
                            "régression : palier {} (Elo en baisse sur {} mesures)",
                            mv.stage(),
                            elo::LOW_STREAK
                        );
                        tr.set_env_config(&env_cfg(mv.stage()));
                        promoted = Some(mv);
                    }
                }
                Err(e) => eprintln!("mesure d'Elo en échec : {e}"),
            }
            elo_last = Some(Instant::now());
        }
        println!(
            "{it} {cur_stage} {steps} {:.0} {:.3} {:.1} {:.2} {:.2} {} {} {:.3} {:.4} {:.2} {:.2} {} {} {} {:.2} {:.0} {:.4} {:.2e}",
            s.steps as f64 / dt,
            s.reward_mean,
            s.length_mean,
            s.touch_rate,
            s.goal_rate,
            s.goals,
            s.own_goals,
            s.entropy,
            s.kl,
            s.collect_seconds,
            s.train_seconds,
            s.kick_won,
            s.kick_lost,
            s.kick_neutral,
            s.kick_touch_s_sum / s.kick_touched.max(1) as f64,
            s.kick_speed_sum / s.kick_touched.max(1) as f64,
            s.ent_coef,
            s.lr
        );
        if let Ok(mut m) = metrics.lock() {
            m.steps_total = steps;
            m.steps_per_second = s.steps as f64 / dt;
            m.tick_skip = tick_skip;
            m.episodes_total = eps;
            m.reward_mean = s.reward_mean;
            m.episode_length_mean = s.length_mean;
            m.policy_loss = s.policy_loss;
            m.value_loss = s.value_loss;
            m.entropy = s.entropy;
            m.kl = s.kl;
            m.entropy_target = tr.explore.target(tr.entropy_actions());
            m.entropy_scale = tr.explore.scale;
            m.entropy_backoffs = backoffs;
            m.ent_coef = s.ent_coef;
            m.clip_fraction = s.clip_fraction;
            m.epochs_run = s.epochs_run as f64;
            m.kl_last_epoch = s.kl_last_epoch;
            m.entropy_smoothed = s.entropy_smoothed;
            m.bc_loss = s.bc_loss;
            m.bc_lambda = s.bc_lambda;
            m.learning_rate = s.lr;
            m.touch_total = touches;
            mech_total.add(&s.mechanics);
            m.mechanics = mech_total.clone();
            drill_total.add(&s.drill);
            m.drill_mechanics = drill_total.mechanics.clone();
            m.drill_bonus = drill_total.bonus.clone();
            m.drill_episodes = drill_total.episodes;
            m.drill_recovery = drill_total.recovery;
            boost_total.add(&s.boost);
            m.boost_pickups_small = boost_total.pickups_small;
            m.boost_pickups_big = boost_total.pickups_big;
            if s.boost.steps > 0 {
                m.boost_mean = s.boost.boost_sum / s.boost.steps as f64;
                m.boost_empty_fraction = s.boost.empty_steps as f64 / s.boost.steps as f64;
            }
            m.hit_speed_record = m.hit_speed_record.max(s.boost.hit_speed_max);
            if s.boost.hits > 0 {
                m.hit_speed_mean = s.boost.hit_speed_sum / s.boost.hits as f64;
            }
            m.drill_success = drill_total.success;
            m.drill_dribble_goal = drill_total.dribble_goal;
            if let Some(dc) = drill_curr.as_mut() {
                dc.update(&s.drill.episodes, &s.drill.success);
                m.drill_difficulty =
                    Some(std::array::from_fn(|i| dc.level(scenarios::Drill::ALL[i])));
            }
            m.drill_saves = drill_total.saves;
            m.drill_rings = drill_total.rings;
            m.clips_saved_known = clips_saved;
            m.clips_top_score = clip_store
                .as_ref()
                .map_or(0.0, |c| c.top_min_score() as f64);
            m.goals_scored_total = goals;
            m.goals_conceded_total = own_goals;
            m.goal_rate = goal_rate;
            m.kickoffs_won = kick_won;
            m.kickoffs_lost = kick_lost;
            m.kickoffs_neutral = kick_neutral;
            if s.kick_touched > 0 {
                m.kickoff_first_touch_seconds = s.kick_touch_s_sum / s.kick_touched as f64;
                m.kickoff_touch_speed = s.kick_speed_sum / s.kick_touched as f64;
            }
            m.curriculum_stage = tr_stage_now(&curriculum, cur_stage);
            m.pool_size = tr.pool.len() as u64;
            m.pool_snapshots_total = tr.pool.snapshots_taken;
            sp_goals[0][0] += s.cur_goals;
            sp_goals[0][1] += s.cur_conceded;
            sp_goals[1][0] += s.pool_goals;
            sp_goals[1][1] += s.pool_conceded;
            m.selfplay_goals = sp_goals;
            m.stage_up_total = stage_up;
            m.stage_down_total = stage_down;
            m.elo_age_seconds = elo_last.map_or(0.0, |t| t.elapsed().as_secs_f64());
            m.observe_iteration(dt);
            m.checkpoint_age_seconds = saver_last.elapsed().as_secs_f64();
        }
        if saver_last.elapsed() > ckpt_every || promoted.is_some() {
            let mut s = Saver {
                tr: &tr,
                out: &out,
                curriculum: &curriculum,
                metrics: &metrics,
                last: saver_last,
            };
            s.save();
            saver_last = s.last;
        }
    }
    let mut s = Saver {
        tr: &tr,
        out: &out,
        curriculum: &curriculum,
        metrics: &metrics,
        last: saver_last,
    };
    s.save();
    eprintln!("terminé : {steps} pas, export dans {}", out.display());
}
