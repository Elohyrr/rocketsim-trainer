//! Humain simple scripté : conduit comme un joueur qui se contente de taper la balle (voir `learner --vs-humain`
//! et le test `crates/game/tests/humain_vs_bot.rs`). Pas d'apprentissage ici, seulement un contrôleur de test.

use sim_core::Snapshot;

use crate::Rng;

/// Réglages de l'humain simple.
#[derive(Clone, Copy, Debug)]
pub struct HumanCfg {
    /// Probabilité de boost par décision, en ligne droite vers la balle lointaine et boost disponible.
    pub boost_prob: f32,
    /// Probabilité par décision d'une direction aléatoire (erreur de manette).
    pub noise: f32,
    /// Distance (uu) en dessous de laquelle il vise la balle même au lieu du point derrière.
    pub strike_dist: f32,
    /// Style « défenseur » : n'attaque que si la balle est dans sa moitié, sinon garde la cage (contre-attaque).
    pub defend: bool,
}

impl Default for HumanCfg {
    fn default() -> Self {
        Self {
            boost_prob: 0.25,
            noise: 0.08,
            strike_dist: 700.0,
            defend: false,
        }
    }
}

/// Commandes continues de l'humain simple.
#[derive(Clone, Copy, Debug)]
pub struct HumanControls {
    pub throttle: f32,
    pub steer: f32,
    pub boost: bool,
}

/// Décision de l'humain simple pour la voiture d'indice `me` du snapshot (`attack_y` = +1 bleu, −1 orange).
pub fn human_controls(
    s: &Snapshot,
    me: usize,
    attack_y: f32,
    cfg: &HumanCfg,
    rng: &mut Rng,
) -> HumanControls {
    let c = &s.cars[me];
    let b = s.ball.pos;
    let goal = [0.0, attack_y * 5120.0];
    // Point d'approche : derrière la balle sur la ligne balle → but adverse.
    let (gx, gy) = (goal[0] - b[0], goal[1] - b[1]);
    let gl = (gx * gx + gy * gy).sqrt().max(1.0);
    let u = [gx / gl, gy / gl];
    let (rx, ry) = (b[0] - c.pos[0], b[1] - c.pos[1]);
    let to_ball = (rx * rx + ry * ry).sqrt();
    // `ahead` : de combien la balle est devant la voiture dans la direction du but adverse ; `lat` : écart latéral
    // de la voiture à la ligne balle → but.
    let ahead = rx * u[0] + ry * u[1];
    let lat = rx * u[1] - ry * u[0];
    let guarding = cfg.defend && b[1] * attack_y > -300.0;
    let target = if guarding {
        // Balle côté adverse : revenir devant sa cage, légèrement décalé vers la balle.
        [b[0] * 0.3, -attack_y * 3200.0]
    } else if ahead > 0.0 {
        // Voiture côté de son propre but : se placer sur la ligne, un peu derrière la balle, puis la pousser.
        let k = (lat.abs() * 0.8).clamp(110.0, cfg.strike_dist);
        [b[0] - u[0] * k, b[1] - u[1] * k]
    } else {
        // Voiture au-delà de la balle : contourner par le côté pour revenir derrière elle.
        let side = if lat >= 0.0 { -1.0 } else { 1.0 };
        [
            b[0] - u[0] * 1000.0 + u[1] * side * 600.0,
            b[1] - u[1] * 1000.0 - u[0] * side * 600.0,
        ]
    };
    let (dx, dy) = (target[0] - c.pos[0], target[1] - c.pos[1]);
    let cross = c.forward[0] * dy - c.forward[1] * dx;
    let dot = c.forward[0] * dx + c.forward[1] * dy;
    let ang = cross.atan2(dot);
    let mut steer = (ang * 2.5).clamp(-1.0, 1.0);
    if rng.unit() < cfg.noise {
        steer = rng.range(-1.0, 1.0);
    }
    // Cible dans le dos : il recule en braquant (demi-tour), sinon accélère.
    let guard_dist = ((target[0] - c.pos[0]).powi(2) + (target[1] - c.pos[1]).powi(2)).sqrt();
    let throttle = if guarding && guard_dist < 400.0 {
        0.0
    } else if ang.abs() > 2.4 && to_ball < 900.0 {
        -1.0
    } else {
        1.0
    };
    let boost = throttle > 0.0
        && !guarding
        && ang.abs() < 0.25
        && to_ball > 1500.0
        && c.boost > 5.0
        && rng.unit() < cfg.boost_prob;
    HumanControls {
        throttle,
        steer,
        boost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::{BallSnapshot, CarSnapshot};

    fn snap(car: [f32; 3], fwd: [f32; 3], ball: [f32; 3]) -> Snapshot {
        Snapshot {
            tick: 0,
            ball: BallSnapshot {
                pos: ball,
                vel: [0.0; 3],
                ang_vel: [0.0; 3],
            },
            cars: vec![CarSnapshot {
                id: 0,
                blue: true,
                pos: car,
                vel: [0.0; 3],
                ang_vel: [0.0; 3],
                forward: fwd,
                right: [fwd[1], -fwd[0], 0.0],
                up: [0.0, 0.0, 1.0],
                boost: 50.0,
                on_ground: true,
                has_flip_or_jump: true,
                is_flipping: false,
                air_time_since_jump: 0.0,
                wheels_contact: 4,
                last_controls: [0.0; 8],
            }],
            pads: vec![],
        }
    }

    fn calm() -> HumanCfg {
        HumanCfg {
            noise: 0.0,
            boost_prob: 0.0,
            ..HumanCfg::default()
        }
    }

    /// Voiture bleue derrière la balle, face au but adverse (+Y) : elle fonce tout droit.
    #[test]
    fn drives_straight_when_lined_up() {
        let s = snap([0.0, -2000.0, 17.0], [0.0, 1.0, 0.0], [0.0, 0.0, 93.0]);
        let c = human_controls(&s, 0, 1.0, &calm(), &mut Rng::new(1));
        assert_eq!(c.throttle, 1.0);
        assert!(c.steer.abs() < 0.2, "{c:?}");
    }

    /// Balle d'un côté puis de l'autre : la direction change de signe.
    #[test]
    fn steers_opposite_ways_for_opposite_sides() {
        let a = snap([0.0, 0.0, 17.0], [0.0, 1.0, 0.0], [2000.0, 500.0, 93.0]);
        let b = snap([0.0, 0.0, 17.0], [0.0, 1.0, 0.0], [-2000.0, 500.0, 93.0]);
        let ca = human_controls(&a, 0, 1.0, &calm(), &mut Rng::new(1));
        let cb = human_controls(&b, 0, 1.0, &calm(), &mut Rng::new(1));
        assert!(ca.steer * cb.steer < 0.0, "{ca:?} {cb:?}");
    }

    /// Défenseur : balle côté adverse, il se gare devant sa cage et s'arrête.
    #[test]
    fn defender_parks_in_front_of_its_goal() {
        let cfg = HumanCfg {
            defend: true,
            ..calm()
        };
        let s = snap([0.0, -3200.0, 17.0], [0.0, 1.0, 0.0], [0.0, 3000.0, 93.0]);
        let c = human_controls(&s, 0, 1.0, &cfg, &mut Rng::new(1));
        assert_eq!(c.throttle, 0.0);
        assert!(!c.boost);
    }
}
