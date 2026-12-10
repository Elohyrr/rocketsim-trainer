//! Diagnostic « humain simple contre bot » sur le CHEMIN DE JEU RÉEL (`World` + `Brain`, 120 Hz fixe, coups d'envoi
//! et remises en jeu de `rst play --vs-bot`), sans fenêtre. Le joueur bleu est l'humain scripté de
//! `rl_env::human` ; le bot conduit l'orange.
//!
//! Ignoré sans politique : `RST_TEST_POLICY=/chemin/policy.safetensors` (avec `policy.json` voisin) puis
//! `cargo test -p game --release --test humain_vs_bot -- --nocapture`. Variables : `HUMAIN_MATCHS` (5),
//! `HUMAIN_SECONDES` (300 s de jeu par match), `HUMAIN_BOOST` (0,25), `HUMAIN_BRUIT` (0,08), `HUMAIN_DEFENSE` (0 ; 1 = style défenseur).

use game::bot::{Brain, Role};
use game::input::{Actions, RawInput};
use game::world::{Event, World};
use rl_env::Rng;
use rl_env::human::{HumanCfg, human_controls};

fn env_f(name: &str, d: f32) -> f32 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(d)
}

#[test]
fn humain_simple_contre_le_bot_dans_le_vrai_jeu() {
    let Ok(policy) = std::env::var("RST_TEST_POLICY") else {
        eprintln!("RST_TEST_POLICY absent : diagnostic ignoré");
        return;
    };
    let dir = sim_core::meshes_dir_from_env().unwrap_or_else(|e| panic!("{e}"));
    sim_core::init_meshes(&dir).unwrap();
    let matches = env_f("HUMAIN_MATCHS", 5.0) as u32;
    let secondes = env_f("HUMAIN_SECONDES", 300.0);
    let cfg = HumanCfg {
        boost_prob: env_f("HUMAIN_BOOST", 0.25),
        noise: env_f("HUMAIN_BRUIT", 0.08),
        defend: env_f("HUMAIN_DEFENSE", 0.0) > 0.0,
        ..Default::default()
    };
    let (mut human_goals, mut bot_goals) = (0u32, 0u32);
    for m in 0..matches {
        let brain = Brain::load(std::path::Path::new(&policy)).expect("politique");
        let mut w = World::with_bot(brain, Role::VsBot).expect("monde");
        let mut rng = Rng::new(0x5eed + u64::from(m));
        let frames = (secondes * 60.0) as u32;
        let mut input = RawInput::default();
        for f in 0..frames {
            // Le joueur décide à 15 Hz au plus (comme un humain qui tient la manette), à partir de l'état courant.
            if f % 4 == 0 {
                let snap = &w.cur;
                let me = snap
                    .cars
                    .iter()
                    .position(|c| c.blue)
                    .expect("voiture bleue");
                let c = human_controls(snap, me, 1.0, &cfg, &mut rng);
                input = RawInput {
                    throttle: c.throttle,
                    steer: c.steer,
                    boost: c.boost,
                    ..Default::default()
                };
            }
            for e in w.advance(1.0 / 60.0, &input, &Actions::default()) {
                if let Event::Goal { blue } = e {
                    if blue {
                        human_goals += 1;
                    } else {
                        bot_goals += 1;
                    }
                }
            }
        }
        eprintln!(
            "match {m} : humain {} – bot {} (cumul {human_goals} – {bot_goals})",
            w.score[0], w.score[1]
        );
    }
    let total = f64::from((human_goals + bot_goals).max(1));
    eprintln!(
        "TOTAL {matches} matchs de {secondes} s : humain {human_goals} – bot {bot_goals} (part du bot {:.1} %)",
        100.0 * f64::from(bot_goals) / total
    );
}
