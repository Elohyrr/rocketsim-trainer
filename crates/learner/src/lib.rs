//! Learner PPO (burn, backend CPU `Flex`) pour l'env `rl-env` : politique et critique MLP séparées,
//! actions discrètes, GAE, objectif clippé. Spike M2 : voir `docs/decisions.md` (D1) et `docs/bench.md`.

pub mod best;
pub mod clips;
pub mod curriculum;
pub mod drill_curriculum;
pub mod elo;
pub mod eval;
pub mod explore;
pub mod humain;
pub mod jellyfin;
pub mod measure;
pub mod metrics;
pub mod pause;
pub mod pool;
pub mod ppo;
