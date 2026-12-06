//! PPO discret : acteur/critique MLP, GAE(λ), objectif clippé, Adam.

use std::collections::BTreeMap;
use std::path::Path;

use crate::explore::Explore;
use crate::pool::{POOL_SHARE, Pool};
use burn::module::{Module, Param};
use burn::nn::{Linear, LinearConfig};
use burn::optim::{AdamConfig, GradientsParams, ModuleOptimizer};
use burn::tensor::activation::log_softmax;
use burn::tensor::{Device, Tensor, TensorData};
use policy_runtime::{Tensor as StTensor, write_safetensors};
use rl_env::{
    ANALOG_LOGIT_GAP, ActionTable, EnvConfig, KickoffResult, N_ACTIONS_V1, N_ACTIONS_V2,
    NEW_ACTION_BIAS, OBS_DIM, OBS_DIM_V1, OBS_DIM_V2, Opponent, Outcome, Rng, VecEnv,
};

#[derive(Module, Debug)]
pub struct Mlp {
    l0: Linear,
    l1: Linear,
    out: Linear,
}

impl Mlp {
    pub fn new(n_in: usize, hidden: usize, n_out: usize, device: &Device) -> Self {
        Self {
            l0: LinearConfig::new(n_in, hidden).init(device),
            l1: LinearConfig::new(hidden, hidden).init(device),
            out: LinearConfig::new(hidden, n_out).init(device),
        }
    }
    /// Agrandit la couche d'entrée à `n_in` entrées ; les poids des entrées ajoutées sont nuls.
    pub fn widen_input(self, n_in: usize) -> Self {
        let w = self.l0.weight.val();
        let [rows, hidden] = w.dims();
        if rows >= n_in {
            return self;
        }
        let pad = Tensor::zeros([n_in - rows, hidden], &w.device());
        let weight = Param::from_tensor(Tensor::cat(vec![w, pad], 0).detach());
        Self {
            l0: Linear {
                weight,
                bias: self.l0.bias,
            },
            ..self
        }
    }

    /// Agrandit la couche de sortie à `n_out` sorties ; les actions ajoutées sont initialisées par [`grow_output`],
    /// comme dans [`Mlp::from_tensors`] (checkpoint complet et politique exportée donnent le même réseau), les
    /// autres logits sont inchangés.
    pub fn widen_output(self, n_out: usize) -> Self {
        let w = self.out.weight.val();
        let [hidden, cols] = w.dims();
        if cols >= n_out {
            return self;
        }
        let dev = w.device();
        let b = self.out.bias.as_ref().expect("biais").val();
        let (wd, bd) = grow_output(&to_vec(w), &to_vec(b), hidden, cols, n_out);
        Self {
            out: Linear {
                weight: Param::from_tensor(tensor2(wd, hidden, n_out, &dev).detach()),
                bias: Some(Param::from_tensor(
                    Tensor::<1>::from_data(TensorData::new(bd, [n_out]), &dev).detach(),
                )),
            },
            ..self
        }
    }

    /// Met à zéro les poids des entrées `from..to` de la couche d'entrée (biais et autres couches inchangés).
    pub fn zero_inputs(self, from: usize, to: usize) -> Self {
        let w = self.l0.weight.val();
        let [rows, hidden] = w.dims();
        let to = to.min(rows);
        if from >= to {
            return self;
        }
        let dev = w.device();
        let mut parts = Vec::new();
        if from > 0 {
            parts.push(w.clone().slice([0..from, 0..hidden]));
        }
        parts.push(Tensor::zeros([to - from, hidden], &dev));
        if to < rows {
            parts.push(w.slice([to..rows, 0..hidden]));
        }
        let weight = Param::from_tensor(Tensor::cat(parts, 0).detach());
        Self {
            l0: Linear {
                weight,
                bias: self.l0.bias,
            },
            ..self
        }
    }

    /// Poids au format `policy.N.weight` / `policy.N.bias` (celui de `policy.safetensors`).
    pub fn to_tensors(&self) -> BTreeMap<String, StTensor> {
        let mut t = BTreeMap::new();
        let layers = [
            ("policy.0", &self.l0),
            ("policy.1", &self.l1),
            ("policy.2", &self.out),
        ];
        for (name, l) in layers {
            let w = l.weight.val().into_data();
            let shape = w.shape().to_vec();
            t.insert(
                format!("{name}.weight"),
                StTensor {
                    shape,
                    data: w.try_to_vec::<f32>().expect("f32"),
                },
            );
            let b = l.bias.as_ref().expect("biais").val().into_data();
            t.insert(
                format!("{name}.bias"),
                StTensor {
                    shape: b.shape().to_vec(),
                    data: b.try_to_vec::<f32>().expect("f32"),
                },
            );
        }
        t
    }

    /// Réseau de mêmes dimensions que `self`, avec les poids de `t` (format de [`Mlp::to_tensors`]).
    pub fn from_tensors(
        &self,
        t: &BTreeMap<String, StTensor>,
        device: &Device,
    ) -> Result<Mlp, String> {
        // `grow_in` : une couche d'entrée plus étroite (réseau d'avant une observation élargie) est complétée de
        // poids nuls ; `grow_out` : une sortie plus étroite (table d'actions élargie) l'est par [`grow_output`]
        // (politique seulement : une sortie unique de critique ne grandit pas).
        let layer =
            |name: &str, l: &Linear, grow_in: bool, grow_out: bool| -> Result<Linear, String> {
                let w = t
                    .get(&format!("{name}.weight"))
                    .ok_or(format!("{name}.weight absent"))?;
                let b = t
                    .get(&format!("{name}.bias"))
                    .ok_or(format!("{name}.bias absent"))?;
                let [r, c] = l.weight.dims();
                let [fr, fc] = match w.shape[..] {
                    [a, b] => [a, b],
                    _ => return Err(format!("{name} : dimensions {:?} inattendues", w.shape)),
                };
                let ok_in = fr == r || (grow_in && fr < r);
                let ok_out = fc == c || (grow_out && c > 1 && fc < c && fc > 1);
                if !ok_in || !ok_out || b.shape != [fc] || w.data.len() != fr * fc {
                    return Err(format!(
                        "{name} : dimensions {:?} au lieu de [{r}, {c}]",
                        w.shape
                    ));
                }
                // Lignes ajoutées (entrées) nulles, puis colonnes ajoutées (actions).
                let mut rows = vec![0.0f32; r * fc];
                rows[..fr * fc].copy_from_slice(&w.data);
                let (wd, bd) = grow_output(&rows, &b.data, r, fc, c);
                Ok(Linear {
                    weight: Param::from_tensor(tensor2(wd, r, c, device).detach()),
                    bias: Some(Param::from_tensor(
                        Tensor::<1>::from_data(TensorData::new(bd, [c]), device).detach(),
                    )),
                })
            };
        Ok(Mlp {
            l0: layer("policy.0", &self.l0, true, false)?,
            l1: layer("policy.1", &self.l1, false, false)?,
            out: layer("policy.2", &self.out, false, true)?,
        })
    }

    pub fn forward(&self, x: Tensor<2>) -> Tensor<2> {
        let x = self.l0.forward(x).tanh();
        let x = self.l1.forward(x).tanh();
        self.out.forward(x)
    }
}

#[derive(Module, Debug)]
pub struct ActorCritic {
    pub policy: Mlp,
    pub value: Mlp,
}

#[derive(Clone, Debug)]
pub struct PpoConfig {
    pub n_envs: usize,
    pub threads: usize,
    pub horizon: usize,
    pub hidden: usize,
    pub epochs: usize,
    pub minibatch: usize,
    pub gamma: f32,
    pub lambda: f32,
    pub clip: f32,
    pub vf_coef: f32,
    pub seed: u64,
}

impl PpoConfig {
    /// Réglages « par décision » ramenés à la seconde de jeu pour un `tick_skip` : γ et λ élevés à la puissance
    /// `tick_skip / 8` (même horizon en secondes : 0,99 → ≈ 0,995 et 0,95 → ≈ 0,975 à 30 Hz), horizon de collecte
    /// et minibatch multipliés par `8 / tick_skip` (128 décisions = 8,5 s de jeu par env à 15 Hz, 256 à 30 Hz ;
    /// même nombre de minibatchs par itération). Les cadences en itérations (gel de la copie, pool, curriculum) gardent
    /// ainsi la même durée de jeu.
    pub fn for_tick_skip(tick_skip: u32) -> Self {
        let base = Self::default();
        let r = f64::from(tick_skip.max(1)) / f64::from(rl_env::REF_TICK_SKIP);
        Self {
            gamma: f64::from(base.gamma).powf(r) as f32,
            lambda: f64::from(base.lambda).powf(r) as f32,
            horizon: ((base.horizon as f64 / r).round() as usize).max(1),
            minibatch: ((base.minibatch as f64 / r).round() as usize).max(1),
            ..base
        }
    }
}

impl Default for PpoConfig {
    fn default() -> Self {
        Self {
            n_envs: 16,
            threads: 2,
            horizon: 128,
            hidden: 128,
            epochs: 4,
            minibatch: 512,
            gamma: 0.99,
            lambda: 0.95,
            clip: 0.2,
            vf_coef: 0.5,
            seed: 1,
        }
    }
}

/// Statistiques d'une itération.
#[derive(Clone, Debug, Default)]
pub struct IterStats {
    pub steps: u64,
    pub episodes: u64,
    pub touches: u64,
    /// Épisodes finis par un but marqué (+Y) / un but contre son camp (-Y).
    pub goals: u64,
    pub own_goals: u64,
    /// Coups d'envoi terminés (exclus de `episodes`, `touches`, `goals` et `own_goals` : ils ne doivent pas
    /// peser sur la promotion du curriculum) : gagnés / perdus / neutres.
    pub kick_won: u64,
    pub kick_lost: u64,
    pub kick_neutral: u64,
    /// Somme des temps (s) jusqu'au premier toucher de l'agent et nombre de kickoffs touchés.
    pub kick_touch_s_sum: f64,
    pub kick_touched: u64,
    /// Self-play (hors coups d'envoi) : buts marqués / encaissés contre la copie gelée (`cur_*`) et contre le pool.
    pub cur_goals: u64,
    pub cur_conceded: u64,
    pub pool_goals: u64,
    pub pool_conceded: u64,
    /// Somme des vitesses (uu/s) au contact.
    pub kick_speed_sum: f64,
    pub reward_mean: f64,
    pub length_mean: f64,
    pub touch_rate: f64,
    pub goal_rate: f64,
    pub policy_loss: f64,
    pub value_loss: f64,
    pub entropy: f64,
    pub kl: f64,
    /// Mécaniques détectées pendant l'itération (voiture de l'agent).
    pub mechanics: mechanics::Counts,
    /// Drills : épisodes par drill, mécaniques vues en drill, bonus payés (voir `docs/drills.md`).
    pub drill: rl_env::DrillReport,
    /// Boost de l'agent en match : ramassages, niveau moyen, part du temps à 0.
    pub boost: rl_env::BoostReport,
    /// Clips rejouables finis pendant l'itération (vide sans `EnvConfig::record_clips`).
    pub clips: Vec<rl_env::clip::Clip>,
    /// Perte de clonage moyenne (entropie croisée sur les démonstrations) et poids λ utilisé (0 si coupé).
    pub bc_loss: f64,
    pub bc_lambda: f64,
    /// Coefficient d'entropie et lr utilisés, époques PPO effectivement faites (plafond de KL).
    pub ent_coef: f64,
    pub lr: f64,
    pub epochs_run: usize,
    /// Part des décisions avec |ratio − 1| > clip, KL moyenne de la dernière époque faite.
    pub clip_fraction: f64,
    pub kl_last_epoch: f64,
    /// Entropie vue par le régulateur après cette itération (lissée si `--ent-ema`, sinon `entropy`).
    pub entropy_smoothed: f64,
    pub collect_seconds: f64,
    /// Part de `collect_seconds` passée en inférence (hors simulation).
    pub infer_seconds: f64,
    pub train_seconds: f64,
}

/// Mémoire tampon bornée des états de démonstration (anneau : au-delà de `cap`, les plus anciens sont écrasés).
#[derive(Clone, Debug)]
pub struct DemoBuffer {
    od: usize,
    cap: usize,
    obs: Vec<f32>,
    act: Vec<u8>,
    next: usize,
}

impl DemoBuffer {
    pub fn new(od: usize, cap: usize) -> Self {
        Self {
            od,
            cap: cap.max(1),
            obs: Vec::new(),
            act: Vec::new(),
            next: 0,
        }
    }
    pub fn len(&self) -> usize {
        self.act.len()
    }
    pub fn is_empty(&self) -> bool {
        self.act.is_empty()
    }
    pub fn push(&mut self, obs: &[f32], action: u8) {
        debug_assert_eq!(obs.len(), self.od);
        if self.act.len() < self.cap {
            self.obs.extend_from_slice(obs);
            self.act.push(action);
        } else {
            let i = self.next % self.cap;
            self.obs[i * self.od..(i + 1) * self.od].copy_from_slice(obs);
            self.act[i] = action;
        }
        self.next += 1;
    }
    /// `m` échantillons tirés au hasard : observations à plat et actions.
    pub fn sample(&self, rng: &mut Rng, m: usize) -> (Vec<f32>, Vec<usize>) {
        let (mut o, mut a) = (Vec::with_capacity(m * self.od), Vec::with_capacity(m));
        for _ in 0..m {
            let i = (rng.next_u64() % self.act.len() as u64) as usize;
            o.extend_from_slice(&self.obs[i * self.od..(i + 1) * self.od]);
            a.push(self.act[i] as usize);
        }
        (o, a)
    }
}

/// Perte de clonage de comportement mélangée à PPO (voir `docs/demonstration.md`).
#[derive(Clone, Debug)]
pub struct BcConfig {
    /// Poids initial λ0 (0 = désactivé).
    pub lambda0: f32,
    /// Pas de collecte au bout desquels λ atteint 0 (décroissance linéaire).
    pub decay_steps: u64,
    /// Échantillons de démonstration par minibatch PPO.
    pub batch: usize,
    /// Ancre : poids (multiple de λ) de KL(π_réf ‖ π) sur les états de MATCH de la collecte (π_réf = politique au
    /// démarrage du clonage, gelée) ; elle retient la politique là où elle joue déjà bien pendant que la perte de
    /// clonage la déplace sur les états de démonstration.
    pub anchor: f32,
}

impl Default for BcConfig {
    fn default() -> Self {
        Self {
            lambda0: 0.0,
            decay_steps: 30_000_000,
            batch: 128,
            anchor: 50.0,
        }
    }
}

impl BcConfig {
    /// Poids après `steps` pas de collecte.
    pub fn lambda(&self, steps: u64) -> f32 {
        if self.decay_steps == 0 {
            return 0.0;
        }
        (self.lambda0 * (1.0 - steps as f32 / self.decay_steps as f32)).max(0.0)
    }
}

/// Statistiques de perte de l'acteur sur un minibatch.
struct PolStats {
    bc: f64,
    en_match: f64,
    en_n: f64,
    en_all: f64,
    pl: f64,
    kl: f64,
    /// Nombre de décisions dont |ratio − 1| dépasse `clip` (avant la mise à jour).
    clipped: f64,
}

pub struct Trainer {
    pub cfg: PpoConfig,
    env: VecEnv,
    model: ActorCritic,
    opt: ModuleOptimizer,
    /// Optimiseur du critique (l'acteur a `opt`) : les deux sont entraînés en parallèle.
    opt_value: ModuleOptimizer,
    device: Device,
    plain: Device,
    obs: Vec<f32>,
    rng: Rng,
    obs_dim: usize,
    n_actions: usize,
    /// Adversaire self-play : copie gelée de la politique (mise à jour toutes les `FROZEN_EVERY` itérations).
    frozen: Option<Mlp>,
    frozen_age: usize,
    selfplay: bool,
    /// Anciennes politiques (30 % des envs en self-play).
    pub pool: Pool,
    /// Régulateur d'exploration (ent_coef adaptatif, lr décroissant) ; état persisté par le learner.
    pub explore: Explore,
    /// Échauffement du critique : la politique n'est pas mise à jour (voir [`Trainer::load_actor`]).
    pub freeze_policy: bool,
    /// Démonstrations et réglage du clonage ; pas de collecte déjà passés sous clonage (décroissance de λ).
    pub demo: DemoBuffer,
    pub bc: BcConfig,
    pub bc_steps: u64,
    /// Politique de référence de l'ancre (voir [`BcConfig::anchor`]).
    ref_policy: Option<Mlp>,
    /// Décisions par seconde de jeu = 120 / `tick_skip` (écrit dans `policy.json` pour les clients).
    pub tick_skip: u32,
}

/// Itérations entre deux mises à jour de la copie gelée en self-play.
pub const FROZEN_EVERY: usize = 50;

/// Complète une couche de sortie de `from` à `to` colonnes (poids `[rows, from]` à plat ligne par ligne, biais
/// `[from]`) pour une politique d'avant un élargissement de la table d'actions ([`ActionTable::rlgym`]) :
/// - action analogique (indice ≥ [`N_ACTIONS_V2`]) : colonne de poids de sa voisine entière
///   ([`ActionTable::parent`]) et biais de la voisine − [`ANALOG_LOGIT_GAP`]. Son logit vaut celui de la voisine − 8
///   quelle que soit l'observation ; une voisine a au plus 3 actions analogiques, la masse ajoutée reste donc sous
///   3·e⁻⁸ ≈ 0,1 % et les probabilités des anciennes actions baissent d'autant au plus (relatif). Des poids nuls
///   avec un biais fixe ne le garantissent pas : si les logits de la politique sont très négatifs, le biais domine ;
/// - autre action ajoutée (frein à main 78..90 d'un réseau de 78 sorties) : poids nuls, biais [`NEW_ACTION_BIAS`]
///   (comportement d'avant les actions analogiques, inchangé).
///
/// La voisine précède toujours l'action (indice < 90, sans frein à main donc < 78) : elle est lue dans les colonnes
/// déjà complétées, qu'elle vienne du fichier ou ait été ajoutée.
fn grow_output(w: &[f32], b: &[f32], rows: usize, from: usize, to: usize) -> (Vec<f32>, Vec<f32>) {
    let mut wd = vec![0.0f32; rows * to];
    for i in 0..rows {
        wd[i * to..i * to + from].copy_from_slice(&w[i * from..(i + 1) * from]);
    }
    let mut bd = vec![NEW_ACTION_BIAS; to];
    bd[..from].copy_from_slice(b);
    if to > from {
        let table = ActionTable::rlgym();
        for j in from..to {
            if let Some(p) = table.parent(j).filter(|&p| p < j) {
                for i in 0..rows {
                    wd[i * to + j] = wd[i * to + p];
                }
                bd[j] = bd[p] - ANALOG_LOGIT_GAP;
            }
        }
    }
    (wd, bd)
}

/// Mêmes dimensions de couches (un checkpoint d'une autre forme ne doit pas passer pour le format essayé).
fn same_dims(a: &Mlp, b: &Mlp) -> bool {
    a.l0.weight.dims() == b.l0.weight.dims()
        && a.l1.weight.dims() == b.l1.weight.dims()
        && a.out.weight.dims() == b.out.weight.dims()
}

fn tensor2(v: Vec<f32>, rows: usize, cols: usize, d: &Device) -> Tensor<2> {
    Tensor::from_data(TensorData::new(v, [rows, cols]), d)
}

fn to_vec<const D: usize>(t: Tensor<D>) -> Vec<f32> {
    t.into_data().try_to_vec::<f32>().expect("f32")
}

fn scalar(t: Tensor<1>) -> f64 {
    f64::from(to_vec(t)[0])
}

impl Trainer {
    pub fn new(cfg: PpoConfig, env_cfg: EnvConfig) -> Result<Self, rl_env::SimError> {
        let env_cfg_selfplay = env_cfg.opponent == Opponent::SelfPlay;
        let tick_skip = env_cfg.tick_skip;
        let mut env = VecEnv::new(cfg.n_envs, cfg.threads, env_cfg, cfg.seed)?;
        let (obs_dim, n_actions) = (env.obs_dim(), env.action_count());
        let plain = Device::flex();
        let device = plain.clone().autodiff();
        device.seed(cfg.seed);
        let model = ActorCritic {
            policy: Mlp::new(obs_dim, cfg.hidden, n_actions, &device),
            value: Mlp::new(obs_dim, cfg.hidden, 1, &device),
        };
        let opt = AdamConfig::new().with_epsilon(1e-5).init();
        let opt_value = AdamConfig::new().with_epsilon(1e-5).init();
        let obs = env.reset();
        let selfplay = env_cfg_selfplay;
        Ok(Self {
            rng: Rng::new(cfg.seed ^ 0xA5A5),
            explore: Explore::default(),
            freeze_policy: false,
            demo: DemoBuffer::new(obs_dim, 50_000),
            bc: BcConfig::default(),
            bc_steps: 0,
            ref_policy: None,
            tick_skip,
            cfg,
            env,
            model,
            opt,
            opt_value,
            device,
            plain,
            obs,
            obs_dim,
            n_actions,
            frozen: None,
            frozen_age: 0,
            selfplay,
            pool: Pool::new(None),
        })
    }

    /// Collecte `horizon × n_envs` pas puis fait `epochs` passes PPO.
    pub fn iteration(&mut self) -> IterStats {
        let (n, h, od, na) = (
            self.cfg.n_envs,
            self.cfg.horizon,
            self.obs_dim,
            self.n_actions,
        );
        let t0 = std::time::Instant::now();
        let inner = self.model.valid();
        let idev = self.plain.clone();
        if self.selfplay && (self.frozen.is_none() || self.frozen_age >= FROZEN_EVERY) {
            self.frozen = Some(inner.policy.clone());
            self.frozen_age = 0;
        }
        self.frozen_age += 1;
        if self.selfplay {
            self.pool.since_snapshot += 1;
            if self.pool.is_empty() || self.pool.since_snapshot >= self.pool.every {
                if let Err(e) = self.pool.push(inner.policy.clone()) {
                    eprintln!("pool : instantané non sauvegardé ({e})");
                }
                eprintln!("pool : instantané pris, {} anciens", self.pool.len());
            }
        }
        // Adversaires de l'itération : copie gelée, sauf `POOL_SHARE` des envs contre un ancien tiré du pool.
        let pool_pick = self.pool.pick(&mut self.rng).filter(|_| self.selfplay);
        let on_pool: Vec<bool> = (0..n)
            .map(|_| pool_pick.is_some() && self.rng.unit() < POOL_SHARE)
            .collect();
        let pool_net = pool_pick.and_then(|i| self.pool.get(i)).cloned();
        let mut vs_pool = (0u64, 0u64);

        let mut obs_buf = Vec::with_capacity(h * n * od);
        let mut act_buf = Vec::with_capacity(h * n);
        let mut logp_buf = Vec::with_capacity(h * n);
        let mut val_buf = Vec::with_capacity((h + 1) * n);
        let mut rew_buf = Vec::with_capacity(h * n);
        let mut done_buf = Vec::with_capacity(h * n);
        let mut drill_buf: Vec<bool> = Vec::with_capacity(h * n);
        let mut st = IterStats::default();
        let (mut ret_sum, mut len_sum) = (0.0f64, 0.0f64);

        for _ in 0..h {
            let x = tensor2(self.obs.clone(), n, od, &idev);
            // Acteur, critique et adversaires sont indépendants : un thread chacun (les tirages restent dans
            // le même ordre, donc mêmes actions).
            let ox = self
                .frozen
                .is_some()
                .then(|| tensor2(self.env.opp_obs().to_vec(), n, od, &idev));
            let ti = std::time::Instant::now();
            let (lp, values, opp_lps) = std::thread::scope(|sc| {
                let hv = sc.spawn(|| to_vec(inner.value.forward(x.clone())));
                let ho = ox.as_ref().map(|ox| {
                    let (frozen, pool_net) = (self.frozen.as_ref(), pool_net.as_ref());
                    sc.spawn(move || {
                        let lps = |net: &Mlp| to_vec(log_softmax(net.forward(ox.clone()), 1));
                        (lps(frozen.expect("adversaire gelé")), pool_net.map(lps))
                    })
                });
                let lp = to_vec(log_softmax(inner.policy.forward(x.clone()), 1));
                (
                    lp,
                    hv.join().expect("thread critique"),
                    ho.map(|h| h.join().expect("thread adversaire")),
                )
            });
            st.infer_seconds += ti.elapsed().as_secs_f64();
            let mut acts = Vec::with_capacity(n);
            for e in 0..n {
                let row = &lp[e * na..(e + 1) * na];
                let u = self.rng.unit();
                let (mut c, mut a) = (0.0f32, na - 1);
                for (i, l) in row.iter().enumerate() {
                    c += l.exp();
                    if u < c {
                        a = i;
                        break;
                    }
                }
                acts.push(a);
                act_buf.push(a as f32);
                logp_buf.push(row[a]);
            }
            obs_buf.extend_from_slice(&self.obs);
            val_buf.extend(values);
            let opp_acts = opp_lps.map(|(lp_f, lp_pool)| {
                let sample = |lp: &[f32], rng: &mut Rng| {
                    (0..n)
                        .map(|e| {
                            let row = &lp[e * na..(e + 1) * na];
                            let u = rng.unit();
                            let mut c = 0.0f32;
                            row.iter()
                                .position(|l| {
                                    c += l.exp();
                                    u < c
                                })
                                .unwrap_or(na - 1)
                        })
                        .collect::<Vec<usize>>()
                };
                let mut acts = sample(&lp_f, &mut self.rng);
                if let Some(lp_p) = &lp_pool {
                    let from_pool = sample(lp_p, &mut self.rng);
                    for e in (0..n).filter(|&e| on_pool[e]) {
                        acts[e] = from_pool[e];
                    }
                }
                acts
            });
            let step = self.env.step_vs(&acts, opp_acts.as_deref());
            st.mechanics.add(&step.mechanics);
            st.drill.add(&step.drill_report);
            st.boost.add(&step.boost_report);
            drill_buf.extend(step.in_drill.iter().copied());
            st.clips.extend(step.clips);
            for e in 0..n {
                rew_buf.push(step.reward[e]);
                done_buf.push(step.terminated[e] || step.truncated[e]);
            }
            // Troncature (timeout) : on traite comme une fin d'épisode (valeur future nulle) — approximation
            // acceptable pour des épisodes courts ; voir docs/bench.md.
            for ep in &step.finished {
                // Épisodes de drill : hors stats de curriculum (but, Elo, promotion) et hors compteurs d'épisodes.
                if ep.drill.is_some() {
                    continue;
                }
                if let Some(k) = &ep.kickoff {
                    match k.result {
                        KickoffResult::Won => st.kick_won += 1,
                        KickoffResult::Lost => st.kick_lost += 1,
                        KickoffResult::Neutral => st.kick_neutral += 1,
                    }
                    if let (Some(t), Some(v)) = (k.first_touch_s, k.touch_speed) {
                        st.kick_touched += 1;
                        st.kick_touch_s_sum += f64::from(t);
                        st.kick_speed_sum += f64::from(v);
                    }
                    continue;
                }
                st.episodes += 1;
                if self.selfplay {
                    let (g, c) = (
                        u64::from(ep.outcome == Outcome::Goal),
                        u64::from(ep.outcome == Outcome::OwnGoal),
                    );
                    if on_pool[ep.env] {
                        st.pool_goals += g;
                        st.pool_conceded += c;
                        vs_pool = (vs_pool.0 + 1, vs_pool.1 + c);
                    } else {
                        st.cur_goals += g;
                        st.cur_conceded += c;
                    }
                }
                st.touches += u64::from(ep.touched);
                st.goals += u64::from(ep.outcome == Outcome::Goal);
                st.own_goals += u64::from(ep.outcome == Outcome::OwnGoal);
                ret_sum += f64::from(ep.ret);
                len_sum += f64::from(ep.length);
            }
            self.obs = step.obs;
        }
        if let Some(i) = pool_pick {
            self.pool.record(i, vs_pool.0, vs_pool.1);
        }
        // Valeur de bootstrap.
        let x = tensor2(self.obs.clone(), n, od, &idev);
        val_buf.extend(to_vec(inner.value.forward(x)));

        // GAE.
        let mut adv = vec![0.0f32; h * n];
        let mut last = vec![0.0f32; n];
        for t in (0..h).rev() {
            for e in 0..n {
                let i = t * n + e;
                let nonterm = if done_buf[i] { 0.0 } else { 1.0 };
                let delta =
                    rew_buf[i] + self.cfg.gamma * val_buf[(t + 1) * n + e] * nonterm - val_buf[i];
                last[e] = delta + self.cfg.gamma * self.cfg.lambda * nonterm * last[e];
                adv[i] = last[e];
            }
        }
        let ret: Vec<f32> = (0..h * n).map(|i| adv[i] + val_buf[i]).collect();
        let mean = adv.iter().sum::<f32>() / adv.len() as f32;
        let var = adv.iter().map(|a| (a - mean).powi(2)).sum::<f32>() / adv.len() as f32;
        let adv: Vec<f32> = adv
            .iter()
            .map(|a| (a - mean) / (var.sqrt() + 1e-8))
            .collect();
        st.collect_seconds = t0.elapsed().as_secs_f64();

        // Optimisation.
        let t1 = std::time::Instant::now();
        let total = h * n;
        let mut idx: Vec<usize> = (0..total).collect();
        let (mut pl, mut vl, mut kl, mut cnt) = (0.0, 0.0, 0.0, 0.0);
        let (mut clipped, mut decisions, mut kl_last) = (0.0f64, 0.0f64, 0.0f64);
        // Entropie du garde-fou : seulement sur les décisions de match (les drills l'entraînent mais ne la mesurent pas).
        let (mut en_match, mut en_n, mut en_all) = (0.0f64, 0.0f64, 0.0f64);
        let (ent_coef, lr) = (self.explore.ent_coef as f32, self.explore.lr());
        let bc_lambda = if self.demo.is_empty() {
            0.0
        } else {
            self.bc.lambda(self.bc_steps)
        };
        let mut bc_sum = 0.0f64;
        for _ in 0..self.cfg.epochs {
            let (kl_before, cnt_before) = (kl, cnt);
            for i in (1..total).rev() {
                idx.swap(i, (self.rng.next_u64() % (i as u64 + 1)) as usize);
            }
            for chunk in idx.chunks(self.cfg.minibatch) {
                let m = chunk.len();
                let mut ob = Vec::with_capacity(m * od);
                let mut oh = vec![0.0f32; m * na];
                let (mut olp, mut ad, mut rt) = (Vec::new(), Vec::new(), Vec::new());
                let mut match_w = Vec::with_capacity(m);
                for (j, &i) in chunk.iter().enumerate() {
                    match_w.push(f32::from(u8::from(!drill_buf[i])));
                    ob.extend_from_slice(&obs_buf[i * od..(i + 1) * od]);
                    oh[j * na + act_buf[i] as usize] = 1.0;
                    olp.push(logp_buf[i]);
                    ad.push(adv[i]);
                    rt.push(ret[i]);
                }
                let d = &self.device;
                let device_p = d.clone();
                let n_match = match_w.iter().sum::<f32>().max(1.0);
                // Ancre : log-probabilités de la politique de référence sur ces états (sans gradient).
                let ref_lp = self
                    .ref_policy
                    .as_ref()
                    .filter(|_| bc_lambda > 0.0 && !self.freeze_policy)
                    .map(|r| {
                        let lp = to_vec(log_softmax(
                            r.forward(tensor2(ob.clone(), m, od, &self.plain)),
                            1,
                        ));
                        tensor2(lp, m, na, d)
                    });
                let x = tensor2(ob, m, od, d);
                let onehot = tensor2(oh, m, na, d);
                let old_lp = tensor2(olp, m, 1, d);
                let adv_t = tensor2(ad, m, 1, d);
                let ret_t = tensor2(rt, m, 1, d);

                // Acteur et critique sont indépendants (pertes et optimiseurs séparés) : un thread chacun.
                // Mêmes gradients et même Adam que sur une seule perte somme : les paramètres ne se croisent pas.
                let (freeze, clip, vf_coef) = (self.freeze_policy, self.cfg.clip, self.cfg.vf_coef);
                let anchor = self.bc.anchor;
                // Démonstrations : un lot tiré au hasard, perte appliquée à elles seules (jamais aux états de match).
                let bc_batch = (bc_lambda > 0.0 && !freeze).then(|| {
                    let bm = self.bc.batch.max(1);
                    let (bo, ba) = self.demo.sample(&mut self.rng, bm);
                    let mut oh = vec![0.0f32; bm * na];
                    for (j, &a) in ba.iter().enumerate() {
                        oh[j * na + a.min(na - 1)] = 1.0;
                    }
                    (tensor2(bo, bm, od, d), tensor2(oh, bm, na, d))
                });
                let (policy, value) = (self.model.policy.clone(), self.model.value.clone());
                let (opt_p, opt_v) = (&mut self.opt, &mut self.opt_value);
                let (xp, xv) = (x.clone(), x);
                let (pol, val) = std::thread::scope(|sc| {
                    let hp = sc.spawn(move || {
                        let logits = policy.forward(xp);
                        let logits = if freeze { logits.detach() } else { logits };
                        let logp_all = log_softmax(logits, 1);
                        let logp = (logp_all.clone() * onehot).sum_dim(1);
                        let ratio = (logp.clone() - old_lp.clone()).exp();
                        let clipped = scalar(
                            (ratio.clone() - 1.0)
                                .abs()
                                .greater_elem(clip)
                                .float()
                                .sum()
                                .reshape([1]),
                        );
                        let s1 = ratio.clone() * adv_t.clone();
                        let s2 = ratio.clamp(1.0 - clip, 1.0 + clip) * adv_t;
                        let pol_loss = -(s1.min_pair(s2)).mean();
                        let ent_vec = -(logp_all.clone().exp() * logp_all.clone()).sum_dim(1);
                        let w = tensor2(match_w, m, 1, &device_p);
                        let mut bc_val = 0.0;
                        let stats = PolStats {
                            bc: 0.0,
                            en_match: scalar((ent_vec.clone() * w.clone()).sum().reshape([1])),
                            en_n: scalar(w.clone().sum().reshape([1])),
                            en_all: scalar(ent_vec.clone().sum().reshape([1])),
                            pl: scalar(pol_loss.clone().reshape([1])),
                            kl: scalar((old_lp - logp.clone()).mean().reshape([1])),
                            clipped,
                        };
                        let entropy = ent_vec.mean();
                        if freeze {
                            return (policy, stats);
                        }
                        let mut loss = pol_loss - entropy * ent_coef;
                        if let Some((bx, boh)) = bc_batch {
                            if let Some(rlp) = ref_lp {
                                let kl_ref = (rlp.clone().exp() * (rlp - logp_all)).sum_dim(1);
                                loss = loss + (kl_ref * w).sum() * (bc_lambda * anchor / n_match);
                            }
                            let lp = log_softmax(policy.forward(bx), 1);
                            let ce = -(lp * boh).sum_dim(1).mean();
                            bc_val = scalar(ce.clone().reshape([1]));
                            loss = loss + ce * bc_lambda;
                        }
                        let stats = PolStats {
                            bc: bc_val,
                            ..stats
                        };
                        let grads = GradientsParams::from_grads(loss.backward(), &policy);
                        (opt_p.step(lr, policy, grads), stats)
                    });
                    let vloss = {
                        let v = value.forward(xv);
                        (v - ret_t).powf_scalar(2.0).mean()
                    };
                    let vl = scalar(vloss.clone().reshape([1]));
                    let grads = GradientsParams::from_grads((vloss * vf_coef).backward(), &value);
                    let value = opt_v.step(lr, value, grads);
                    (hp.join().expect("thread acteur"), (value, vl))
                });
                let (policy, stats) = pol;
                let (value, vloss) = val;
                self.model = ActorCritic { policy, value };
                en_match += stats.en_match;
                en_n += stats.en_n;
                en_all += stats.en_all;
                bc_sum += stats.bc;
                pl += stats.pl;
                kl += stats.kl;
                clipped += stats.clipped;
                decisions += m as f64;
                vl += vloss;
                cnt += 1.0;
            }
            st.epochs_run += 1;
            kl_last = (kl - kl_before) / (cnt - cnt_before);
            // Plafond de KL : la politique a trop bougé sur cette époque, on garde les données pour la suivante.
            if kl_last > self.explore.cfg.kl_max {
                break;
            }
        }
        st.train_seconds = t1.elapsed().as_secs_f64();
        st.steps = total as u64;
        st.policy_loss = pl / cnt;
        st.value_loss = vl / cnt;
        // Sans décision de match (rollout entièrement en drill) : repli sur toutes les décisions.
        st.entropy = if en_n > 0.0 {
            en_match / en_n
        } else {
            en_all / total as f64
        };
        st.kl = kl / cnt;
        st.kl_last_epoch = kl_last;
        st.clip_fraction = if decisions > 0.0 {
            clipped / decisions
        } else {
            0.0
        };
        st.bc_loss = bc_sum / cnt;
        st.bc_lambda = f64::from(bc_lambda);
        if bc_lambda > 0.0 {
            // Pas de 1/15 s, comme `explore.steps` : la décroissance de λ dure autant de secondes de jeu à 30 Hz.
            self.bc_steps +=
                total as u64 * u64::from(self.tick_skip) / u64::from(rl_env::REF_TICK_SKIP);
        }
        st.ent_coef = f64::from(ent_coef);
        st.lr = lr;
        // `explore.steps` compte des pas de 1/15 s : à 30 Hz, 2 décisions valent un pas (même lr par seconde de jeu).
        let ref_steps = total as u64 * u64::from(self.tick_skip) / u64::from(rl_env::REF_TICK_SKIP);
        self.explore
            .update(ref_steps, st.entropy, self.entropy_actions());
        st.entropy_smoothed = self.explore.entropy_smoothed().unwrap_or(st.entropy);
        if st.episodes > 0 {
            st.reward_mean = ret_sum / st.episodes as f64;
            st.length_mean = len_sum / st.episodes as f64;
            st.touch_rate = st.touches as f64 / st.episodes as f64;
            st.goal_rate = st.goals as f64 / st.episodes as f64;
        }
        st
    }

    /// Fige la politique actuelle comme référence de l'ancre du clonage.
    pub fn set_reference(&mut self) {
        self.ref_policy = Some(self.model.valid().policy.clone());
    }

    /// Taille de l'observation.
    pub fn obs_dim(&self) -> usize {
        self.obs_dim
    }

    /// Nombre d'actions discrètes (table d'actions de l'env).
    pub fn n_actions(&self) -> usize {
        self.n_actions
    }

    /// Nombre d'actions pour l'entropie visée (`explore.update`, `explore.target`) : plafonné à [`N_ACTIONS_V2`].
    /// La cible `ENT_TARGET_FRAC × ln(n)` reste celle de la table de 90 actions quand les niveaux analogiques ±0,5
    /// la portent à 144 (un seul changement d'apprentissage à la fois : la table d'actions, pas l'exploration).
    pub fn entropy_actions(&self) -> usize {
        self.n_actions.min(N_ACTIONS_V2)
    }

    /// Change la config de l'env (palier de curriculum) : tous les envs sont remis à zéro immédiatement.
    pub fn set_env_config(&mut self, cfg: &EnvConfig) {
        self.tick_skip = cfg.tick_skip;
        self.obs = self.env.set_config(cfg);
        self.selfplay = cfg.opponent == Opponent::SelfPlay;
        if !self.selfplay {
            self.frozen = None;
        }
    }

    /// Logits de la politique pour une observation (backend burn), pour les tests d'équivalence.
    pub fn policy_logits(&self, obs: &[f32]) -> Vec<f32> {
        let x = tensor2(obs.to_vec(), 1, self.obs_dim, &self.plain);
        to_vec(self.model.valid().policy.forward(x))
    }

    /// Exporte la politique en safetensors (lisible par `policy-runtime`) + métadonnées JSON voisines.
    pub fn export(&self, path: &Path) -> std::io::Result<()> {
        let t = self.model.policy.to_tensors();
        write_safetensors(path, &t).map_err(|e| std::io::Error::other(e.to_string()))?;
        let meta = format!(
            "{{\"obs_dim\":{},\"actions\":{},\"hidden\":{},\"activation\":\"tanh\",\"action_table\":\"rlgym-{}\",\"tick_skip\":{}}}\n",
            self.obs_dim, self.n_actions, self.cfg.hidden, self.n_actions, self.tick_skip
        );
        std::fs::write(path.with_extension("json"), meta)
    }

    /// Checkpoint complet des poids (acteur + critique). L'état d'Adam (acteur et critique) n'est ni sauvegardé ni
    /// rechargé : reprise avec moments remis à zéro (rien à agrandir côté optimiseur quand la table grandit).
    pub fn save_checkpoint(&self, path: &Path) -> Result<(), String> {
        self.model
            .clone()
            .save_file(path)
            .map_err(|e| e.to_string())
    }

    /// Charge un checkpoint. Un checkpoint d'avant l'observation adversaire (entrée de `OBS_DIM_V1`) est
    /// reconnu automatiquement : la couche d'entrée est agrandie, les poids des nouvelles entrées sont nuls
    /// (comportement identique tant que l'adversaire est absent).
    /// Remet à zéro les poids d'entrée du bloc adversaire (acteur et critique) : le réseau se comporte alors comme
    /// sans adversaire et réapprend ce bloc. Sert à migrer les checkpoints entraînés avant la correction de
    /// l'ordre des voitures, où ce bloc décrivait la voiture de l'agent (voir `docs/curriculum.md`).
    /// Remplace l'acteur par celui d'une politique exportée (`policy.safetensors`, même architecture) ; le
    /// critique reste tel quel. Sert à repartir d'une politique servie (outil d'essai local) : prévoir un
    /// échauffement du critique (`freeze_policy`) avant d'entraîner la politique.
    pub fn load_actor(&mut self, path: &Path) -> Result<(), String> {
        let t = policy_runtime::read_safetensors(path).map_err(|e| e.to_string())?;
        let policy = self.model.policy.from_tensors(&t, &self.device)?;
        self.model = ActorCritic {
            policy,
            value: self.model.value.clone(),
        };
        Ok(())
    }

    /// Copie de la politique courante, sur le backend sans autodiff (adversaire, référence d'Elo).
    pub fn policy_snapshot(&self) -> Mlp {
        self.model.valid().policy
    }

    /// Backend sans autodiff (celui de [`Trainer::policy_snapshot`]).
    pub fn plain_device(&self) -> Device {
        self.plain.clone()
    }

    /// Chirurgie « jumeau sans boost » (`BOOST_TWIN_GAP`, une fois par état : marqueur dans `--out`). Les actions
    /// avec boost ont une probabilité de 1 − 1e-9 : leurs jumeaux sans boost ne sont jamais tirés, donc jamais
    /// appris (gradient nul). Pour chaque action de sol « gaz 1, sans boost » `t`, la colonne de sortie reprend
    /// celle du parent le plus probable (action avec boost, sans saut ni frein à main, gaz 1, même direction) et
    /// son biais vaut celui du parent − `gap`. Renvoie (masse sans boost avant, après) sur les observations
    /// courantes des envs. À appeler avant la première collecte (le ratio PPO reste cohérent).
    pub fn boost_twin_surgery(&mut self, gap: f32) -> Result<(f64, f64), String> {
        let table = ActionTable::rlgym();
        let na = self.n_actions;
        let od = self.obs_dim;
        let rows = self.obs.len() / od.max(1);
        let mass = |tr: &Trainer| -> (f64, Vec<f64>) {
            let (mut off, mut mean) = (0.0f64, vec![0.0f64; na]);
            for r in 0..rows {
                let l = tr.policy_logits(&tr.obs[r * od..(r + 1) * od]);
                let m = l.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let e: Vec<f64> = l.iter().map(|x| f64::from((x - m).exp())).collect();
                let z: f64 = e.iter().sum();
                for (i, x) in e.iter().enumerate() {
                    mean[i] += x / z / rows as f64;
                    if !table.get(i).boost {
                        off += x / z / rows as f64;
                    }
                }
            }
            (off, mean)
        };
        let (before, mean) = mass(self);
        let mut t = self.model.policy.to_tensors();
        let hidden = t["policy.2.weight"].shape[0];
        let mut done = 0;
        for tw in 0..na.min(table.len()) {
            let c = table.get(tw);
            if c.boost
                || c.jump
                || c.handbrake
                || c.pitch != 0.0
                || c.roll != 0.0
                || c.throttle != 1.0
            {
                continue;
            }
            let parent = (0..na.min(table.len()))
                .filter(|&i| {
                    let p = table.get(i);
                    p.boost && !p.jump && !p.handbrake && p.throttle == 1.0 && p.steer == c.steer
                })
                .max_by(|&a, &b| mean[a].total_cmp(&mean[b]));
            let Some(par) = parent else { continue };
            let w = t.get_mut("policy.2.weight").ok_or("policy.2.weight")?;
            for r in 0..hidden {
                w.data[r * na + tw] = w.data[r * na + par];
            }
            let b = t.get_mut("policy.2.bias").ok_or("policy.2.bias")?;
            b.data[tw] = b.data[par] - gap;
            done += 1;
        }
        let policy = self.model.policy.from_tensors(&t, &self.device)?;
        self.model = ActorCritic {
            policy,
            value: self.model.value.clone(),
        };
        let (after, _) = mass(self);
        eprintln!("chirurgie jumeaux sans boost : {done} actions, écart {gap}");
        Ok((before, after))
    }

    pub fn reset_opponent_inputs(&mut self) {
        let m = self.model.clone();
        self.model = ActorCritic {
            policy: m.policy.zero_inputs(OBS_DIM_V1, OBS_DIM_V2),
            value: m.value.zero_inputs(OBS_DIM_V1, OBS_DIM_V2),
        };
    }

    pub fn load_checkpoint(&mut self, path: &Path) -> Result<(), String> {
        let current = self.model.clone();
        let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            current.try_load_file(path).map_err(|e| e.to_string())
        }));
        if let Ok(Ok(m)) = loaded
            && same_dims(&m.policy, &self.model.policy)
            && same_dims(&m.value, &self.model.value)
        {
            self.model = m;
            return Ok(());
        }
        // Formats historiques (entrées, actions) : d'avant les actions analogiques (89 / 90), d'avant la v3 (43 / 78)
        // et d'avant l'adversaire (33 / 78) ; (89 / 78) par précaution. Le réseau est agrandi aux dimensions
        // courantes (entrées ajoutées nulles, actions ajoutées par `grow_output`) ; le critique garde sa sortie.
        let formats = [
            (OBS_DIM, N_ACTIONS_V2),
            (OBS_DIM, N_ACTIONS_V1),
            (OBS_DIM_V2, N_ACTIONS_V1),
            (OBS_DIM_V1, N_ACTIONS_V1),
        ];
        for (n_in, n_out) in formats {
            if (n_in, n_out) == (self.obs_dim, self.n_actions) {
                continue;
            }
            let legacy = ActorCritic {
                policy: Mlp::new(n_in, self.cfg.hidden, n_out, &self.device),
                value: Mlp::new(n_in, self.cfg.hidden, 1, &self.device),
            };
            let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                legacy
                    .clone()
                    .try_load_file(path)
                    .map_err(|e| e.to_string())
            }));
            if let Ok(Ok(m)) = loaded
                && same_dims(&m.policy, &legacy.policy)
                && same_dims(&m.value, &legacy.value)
            {
                self.model = ActorCritic {
                    policy: m
                        .policy
                        .widen_input(self.obs_dim)
                        .widen_output(self.n_actions),
                    value: m.value.widen_input(self.obs_dim),
                };
                eprintln!(
                    "checkpoint au format historique ({n_in} entrées, {n_out} actions) : réseau agrandi à {} / {}",
                    self.obs_dim, self.n_actions
                );
                return Ok(());
            }
        }
        Err("checkpoint illisible (formats actuel et historiques)".to_string())
    }
}

#[cfg(test)]
mod bc_tests {
    use super::*;

    #[test]
    fn lambda_decroit_lineairement_jusqu_a_zero() {
        let c = BcConfig {
            lambda0: 0.1,
            decay_steps: 1000,
            batch: 8,
            anchor: 50.0,
        };
        assert!((c.lambda(0) - 0.1).abs() < 1e-7);
        assert!((c.lambda(500) - 0.05).abs() < 1e-7);
        assert_eq!(c.lambda(1000), 0.0);
        assert_eq!(c.lambda(5000), 0.0);
        let off = BcConfig { lambda0: 0.0, ..c };
        assert_eq!(off.lambda(0), 0.0);
    }

    #[test]
    fn la_memoire_tampon_est_bornee_et_ecrase_les_plus_anciens() {
        let mut b = DemoBuffer::new(2, 3);
        for i in 0..5u8 {
            b.push(&[f32::from(i), 0.0], i);
        }
        assert_eq!(b.len(), 3);
        let mut rng = Rng::new(1);
        let (o, a) = b.sample(&mut rng, 50);
        assert_eq!(o.len(), 100);
        // Restent les actions 2, 3, 4 (0 et 1 écrasées) ; l'observation suit l'action.
        assert!(a.iter().all(|&x| (2..5).contains(&x)));
        assert!(a.iter().enumerate().all(|(j, &x)| o[j * 2] == x as f32));
    }
}

/// Politique de 90 sorties (prod d'avant les actions analogiques) relue en 144 : probabilités des anciennes actions
/// conservées, nouvelles actions improbables quelle que soit l'observation.
#[cfg(test)]
mod migration_tests {
    use super::*;

    const HIDDEN: usize = 64;

    fn softmax(l: &[f32]) -> Vec<f64> {
        let m = l.iter().fold(f32::NEG_INFINITY, |a, &b| a.max(b));
        let e: Vec<f64> = l.iter().map(|&x| f64::from(x - m).exp()).collect();
        let z: f64 = e.iter().sum();
        e.iter().map(|x| x / z).collect()
    }

    fn logits(net: &Mlp, obs: &[f32], dev: &Device) -> Vec<f32> {
        to_vec(net.forward(tensor2(obs.to_vec(), 1, obs.len(), dev)))
    }

    /// Réseau de `n_out` sorties aléatoire (graine fixe) ; `bias` remplace le biais de sortie s'il est donné.
    fn old_net(n_out: usize, seed: u64, bias: Option<f32>, dev: &Device) -> Mlp {
        dev.seed(seed);
        let m = Mlp::new(OBS_DIM, HIDDEN, n_out, dev);
        let mut t = m.to_tensors();
        if let Some(b) = bias {
            // Biais très négatif, un peu varié d'une action à l'autre.
            let v = &mut t.get_mut("policy.2.bias").unwrap().data;
            for (i, x) in v.iter_mut().enumerate() {
                *x = b + (i % 7) as f32 * 0.3;
            }
        }
        m.from_tensors(&t, dev).unwrap()
    }

    /// Sur 256 observations aléatoires : erreur relative < 1 % sur la probabilité de chaque ancienne action
    /// (`|p_new − p_old| / p_old`, sans renormalisation), masse des nouvelles actions < 1 % (et sous la borne
    /// 3·e⁻⁸ de `grow_output`). Retourne la plus grande erreur relative vue.
    fn assert_preserved(old: &Mlp, new: &Mlp, n_old: usize, dev: &Device) -> f64 {
        let mut rng = Rng::new(17);
        let mut worst = 0.0f64;
        for _ in 0..256 {
            let obs: Vec<f32> = (0..OBS_DIM).map(|_| rng.range(-2.0, 2.0)).collect();
            let po = softmax(&logits(old, &obs, dev));
            let pn = softmax(&logits(new, &obs, dev));
            assert_eq!((po.len(), pn.len()), (n_old, ActionTable::rlgym().len()));
            for i in 0..n_old {
                let rel = (pn[i] - po[i]).abs() / po[i];
                assert!(rel < 0.01, "action {i} : {} → {} ({rel})", po[i], pn[i]);
                worst = worst.max(rel);
            }
            let added: f64 = pn[n_old..].iter().sum();
            assert!(added < 0.01, "masse ajoutée {added}");
            assert!(
                added < 3.0 * (-f64::from(ANALOG_LOGIT_GAP)).exp() * 1.01,
                "{added}"
            );
        }
        worst
    }

    #[test]
    fn a_90_action_policy_keeps_its_probabilities_in_144() {
        let dev = Device::flex();
        let tpl = Mlp::new(OBS_DIM, HIDDEN, ActionTable::rlgym().len(), &dev);
        let old = old_net(N_ACTIONS_V2, 42, None, &dev);
        let new = tpl.from_tensors(&old.to_tensors(), &dev).unwrap();
        let worst = assert_preserved(&old, &new, N_ACTIONS_V2, &dev);
        assert!(worst < 2e-3, "{worst}");
    }

    /// Logits très négatifs (biais de sortie ≈ −10) : « poids nuls, biais −4 » donnerait l'essentiel de la masse
    /// aux actions ajoutées ; la copie de la voisine (biais − 8) non.
    #[test]
    fn very_negative_logits_stay_preserved() {
        let dev = Device::flex();
        let tpl = Mlp::new(OBS_DIM, HIDDEN, ActionTable::rlgym().len(), &dev);
        let old = old_net(N_ACTIONS_V2, 43, Some(-10.0), &dev);
        let new = tpl.from_tensors(&old.to_tensors(), &dev).unwrap();
        assert_preserved(&old, &new, N_ACTIONS_V2, &dev);
        // Contre-exemple : l'ancienne initialisation (poids nuls, biais −4) sur la même observation.
        let obs = vec![0.0f32; OBS_DIM];
        let mut l = logits(&old, &obs, &dev);
        l.resize(ActionTable::rlgym().len(), NEW_ACTION_BIAS);
        let naive: f64 = softmax(&l)[N_ACTIONS_V2..].iter().sum();
        assert!(naive > 0.5, "{naive}");
    }

    /// `widen_output` (checkpoint complet) et `from_tensors` (safetensors) donnent exactement le même réseau,
    /// pour un réseau de 90 comme de 78 sorties ; 78..90 gardent poids nuls et biais `NEW_ACTION_BIAS`.
    #[test]
    fn checkpoint_and_safetensors_paths_agree() {
        let dev = Device::flex();
        let n = ActionTable::rlgym().len();
        let table = ActionTable::rlgym();
        let tpl = Mlp::new(OBS_DIM, HIDDEN, n, &dev);
        for n_old in [N_ACTIONS_V1, N_ACTIONS_V2] {
            let old = old_net(n_old, 44, None, &dev);
            let a = tpl
                .from_tensors(&old.to_tensors(), &dev)
                .unwrap()
                .to_tensors();
            let b = old.clone().widen_output(n).to_tensors();
            assert_eq!(a, b, "{n_old} sorties");
            let (w, bias) = (&a["policy.2.weight"].data, &a["policy.2.bias"].data);
            assert_eq!(a["policy.2.weight"].shape, vec![HIDDEN, n]);
            for j in n_old..n {
                let col = |k: usize| (0..HIDDEN).map(|i| w[i * n + k]).collect::<Vec<f32>>();
                match table.parent(j) {
                    Some(p) => {
                        assert!(p < N_ACTIONS_V1, "voisine {p} de {j}");
                        assert_eq!(col(j), col(p));
                        assert_eq!(bias[j], bias[p] - ANALOG_LOGIT_GAP);
                    }
                    None => {
                        assert!((N_ACTIONS_V1..N_ACTIONS_V2).contains(&j));
                        assert!(col(j).iter().all(|&x| x == 0.0));
                        assert_eq!(bias[j], NEW_ACTION_BIAS);
                    }
                }
            }
        }
    }
}
