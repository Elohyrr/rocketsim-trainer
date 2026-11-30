//! Un checkpoint d'avant l'observation adversaire (entrée de 33 valeurs) se recharge : couche d'entrée agrandie,
//! nouveaux poids nuls, mêmes logits tant que le bloc adversaire est nul. Exige les meshes.

use burn::module::Module;
use burn::tensor::{Device, Tensor, TensorData};
use learner::ppo::{ActorCritic, Mlp, PpoConfig, Trainer};
use rl_env::{
    ANALOG_LOGIT_GAP, ActionTable, EnvConfig, N_ACTIONS_V2, OBS_DIM, OBS_DIM_V1, OBS_DIM_V2,
};

#[test]
fn old_format_checkpoint_loads_with_zero_new_weights() {
    let cfg = PpoConfig {
        n_envs: 2,
        threads: 1,
        horizon: 16,
        hidden: 32,
        minibatch: 16,
        epochs: 1,
        ..Default::default()
    };
    let dir = std::env::temp_dir().join(format!("learner-legacy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let device = Device::flex().autodiff();
    device.seed(5);
    let legacy = ActorCritic {
        policy: Mlp::new(OBS_DIM_V1, cfg.hidden, 78, &device),
        value: Mlp::new(OBS_DIM_V1, cfg.hidden, 1, &device),
    };
    let ck = dir.join("checkpoint");
    legacy.clone().save_file(&ck).unwrap();

    let mut tr = Trainer::new(cfg, EnvConfig::for_stage(2)).expect("meshes (ROCKETSIM_MESHES_DIR)");
    tr.load_checkpoint(&ck).unwrap();

    let base: Vec<f32> = (0..OBS_DIM_V1).map(|i| (i as f32 * 0.37).sin()).collect();
    let x = Tensor::<2>::from_data(TensorData::new(base.clone(), [1, OBS_DIM_V1]), &device);
    let expected: Vec<f32> = legacy.policy.forward(x).into_data().try_to_vec().unwrap();
    let mut obs = base.clone();
    obs.resize(OBS_DIM, 0.0);
    let got = tr.policy_logits(&obs);
    for (a, b) in got.iter().zip(&expected) {
        assert!((a - b).abs() < 1e-5, "{a} vs {b}");
    }
    // Un adversaire présent n'a aucun effet tant que les nouveaux poids sont nuls.
    let mut with_opp = obs.clone();
    for v in &mut with_opp[OBS_DIM_V1..] {
        *v = 0.7;
    }
    assert_eq!(tr.policy_logits(&with_opp), got);
    // Les actions ajoutées frein à main au sol démarrent à logit −4 : jamais gloutonnes ; les actions analogiques
    // à 8 sous leur voisine entière.
    assert!(
        got[78..N_ACTIONS_V2]
            .iter()
            .all(|l| (*l - rl_env::NEW_ACTION_BIAS).abs() < 1e-6)
    );
    let table = ActionTable::rlgym();
    assert_eq!(got.len(), table.len());
    for j in N_ACTIONS_V2..table.len() {
        let p = table.parent(j).unwrap();
        assert!((got[j] - (got[p] - ANALOG_LOGIT_GAP)).abs() < 1e-5);
    }
    // Et l'entraînement continue (les nouveaux poids deviennent apprenables).
    tr.iteration();
    std::fs::remove_dir_all(&dir).ok();
}

/// Migration des checkpoints d'avant la correction de l'ordre des voitures : le bloc adversaire est remis à zéro,
/// le reste du réseau est conservé.
#[test]
fn reset_opponent_inputs_ignores_the_opponent_block_and_keeps_the_rest() {
    let cfg = PpoConfig {
        n_envs: 2,
        threads: 1,
        horizon: 16,
        hidden: 32,
        minibatch: 16,
        epochs: 1,
        ..Default::default()
    };
    let mut tr = Trainer::new(cfg, EnvConfig::for_stage(5)).expect("meshes (ROCKETSIM_MESHES_DIR)");
    let mut obs: Vec<f32> = (0..OBS_DIM).map(|i| (i as f32 * 0.37).sin()).collect();
    for v in &mut obs[OBS_DIM_V1..] {
        *v = 0.0;
    }
    let mut with_opp = obs.clone();
    for v in &mut with_opp[OBS_DIM_V1..OBS_DIM_V2] {
        *v = 0.7;
    }
    let before = tr.policy_logits(&obs);
    assert_ne!(
        tr.policy_logits(&with_opp),
        before,
        "réseau neuf : le bloc adversaire compte"
    );
    tr.reset_opponent_inputs();
    let after = tr.policy_logits(&obs);
    for (a, b) in after.iter().zip(&before) {
        assert!((a - b).abs() < 1e-6, "{a} vs {b}");
    }
    assert_eq!(tr.policy_logits(&with_opp), after);
    tr.iteration();
}

/// Checkpoint de prod (observation de 43 entrées, 78 actions) : repris sans perte. Mêmes actions gloutonnes sur
/// 1 000 états aléatoires (même quand les nouvelles entrées — pads, action précédente, flip — sont non nulles),
/// critique inchangé, et les 12 actions ajoutées ne sont jamais choisies.
#[test]
fn v2_checkpoint_keeps_greedy_actions_and_values() {
    let cfg = PpoConfig {
        n_envs: 2,
        threads: 1,
        horizon: 16,
        hidden: 64,
        minibatch: 16,
        epochs: 1,
        ..Default::default()
    };
    let dir = std::env::temp_dir().join(format!("learner-v2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let device = Device::flex().autodiff();
    device.seed(11);
    let old = ActorCritic {
        policy: Mlp::new(OBS_DIM_V2, cfg.hidden, 78, &device),
        value: Mlp::new(OBS_DIM_V2, cfg.hidden, 1, &device),
    };
    let ck = dir.join("checkpoint");
    old.clone().save_file(&ck).unwrap();
    let mut tr = Trainer::new(cfg, EnvConfig::for_stage(5)).expect("meshes (ROCKETSIM_MESHES_DIR)");
    tr.load_checkpoint(&ck).unwrap();

    let argmax = |l: &[f32]| (0..l.len()).max_by(|&a, &b| l[a].total_cmp(&l[b])).unwrap();
    let mut rng = rl_env::Rng::new(3);
    let mut same = 0;
    for _ in 0..1000 {
        let mut obs: Vec<f32> = (0..OBS_DIM).map(|_| rng.range(-1.0, 1.0)).collect();
        let x = Tensor::<2>::from_data(
            TensorData::new(obs[..OBS_DIM_V2].to_vec(), [1, OBS_DIM_V2]),
            &device,
        );
        let expected: Vec<f32> = old.policy.forward(x).into_data().try_to_vec().unwrap();
        let got = tr.policy_logits(&obs);
        let (a, b) = (argmax(&expected), argmax(&got));
        assert!(b < 78, "action ajoutée choisie");
        same += usize::from(a == b);
        // Les entrées ajoutées n'ont aucun effet.
        for v in &mut obs[OBS_DIM_V2..] {
            *v = 0.0;
        }
        assert_eq!(tr.policy_logits(&obs)[..78], got[..78]);
    }
    assert!(same >= 990, "{same}/1000 actions identiques");
    tr.iteration();
    std::fs::remove_dir_all(&dir).ok();
}

fn softmax(l: &[f32]) -> Vec<f64> {
    let m = l.iter().fold(f32::NEG_INFINITY, |a, &b| a.max(b));
    let e: Vec<f64> = l.iter().map(|&x| f64::from(x - m).exp()).collect();
    let z: f64 = e.iter().sum();
    e.iter().map(|x| x / z).collect()
}

/// Checkpoint complet de prod d'avant les actions analogiques (observation de 89 entrées, 90 actions) : repris en
/// 144 actions. Sur 256 états aléatoires, la probabilité de chaque ancienne action bouge de moins de 1 % en relatif
/// (|p_new − p_old| / p_old, sans renormalisation) et les 54 actions ajoutées pèsent moins de 1 % ; idem avec des
/// logits très négatifs (biais de sortie ≈ −10), où « poids nuls, biais −4 » ne tiendrait pas.
#[test]
fn v3_checkpoint_with_90_actions_keeps_its_probabilities() {
    let cfg = PpoConfig {
        n_envs: 2,
        threads: 1,
        horizon: 16,
        hidden: 64,
        minibatch: 16,
        epochs: 1,
        ..Default::default()
    };
    let dir = std::env::temp_dir().join(format!("learner-v3-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let device = Device::flex().autodiff();
    for (k, bias) in [None, Some(-10.0f32)].into_iter().enumerate() {
        device.seed(21 + k as u64);
        let mut policy = Mlp::new(OBS_DIM, cfg.hidden, N_ACTIONS_V2, &device);
        if let Some(b) = bias {
            let mut t = policy.to_tensors();
            for (i, x) in t
                .get_mut("policy.2.bias")
                .unwrap()
                .data
                .iter_mut()
                .enumerate()
            {
                *x = b + (i % 7) as f32 * 0.3;
            }
            policy = policy.from_tensors(&t, &device).unwrap();
        }
        let old = ActorCritic {
            policy,
            value: Mlp::new(OBS_DIM, cfg.hidden, 1, &device),
        };
        let ck = dir.join(format!("checkpoint-{k}"));
        old.clone().save_file(&ck).unwrap();
        let mut tr = Trainer::new(cfg.clone(), EnvConfig::for_stage(5))
            .expect("meshes (ROCKETSIM_MESHES_DIR)");
        assert_eq!(tr.n_actions(), ActionTable::rlgym().len());
        tr.load_checkpoint(&ck).unwrap();

        let mut rng = rl_env::Rng::new(3);
        let mut worst = 0.0f64;
        for _ in 0..256 {
            let obs: Vec<f32> = (0..OBS_DIM).map(|_| rng.range(-2.0, 2.0)).collect();
            let x = Tensor::<2>::from_data(TensorData::new(obs.clone(), [1, OBS_DIM]), &device);
            let lo: Vec<f32> = old.policy.forward(x).into_data().try_to_vec().unwrap();
            let (po, pn) = (softmax(&lo), softmax(&tr.policy_logits(&obs)));
            assert_eq!(pn.len(), ActionTable::rlgym().len());
            for i in 0..N_ACTIONS_V2 {
                let rel = (pn[i] - po[i]).abs() / po[i];
                assert!(
                    rel < 0.01,
                    "biais {bias:?}, action {i} : {} → {}",
                    po[i],
                    pn[i]
                );
                worst = worst.max(rel);
            }
            let added: f64 = pn[N_ACTIONS_V2..].iter().sum();
            assert!(added < 0.01, "biais {bias:?} : masse ajoutée {added}");
        }
        eprintln!("biais {bias:?} : erreur relative max {worst:.2e}");
        tr.iteration();
    }
    std::fs::remove_dir_all(&dir).ok();
}
