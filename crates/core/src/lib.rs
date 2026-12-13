//! Kern des universellen Spielstand-Decoders.
//!
//! Phase 1 ist rein lesend: Steam-Bibliothek finden, Engine erkennen,
//! Spielstände lokalisieren und jede Datei generisch analysieren
//! (rekursiv auspacken, Format erkennen) – ohne spielspezifischen Code.

pub mod analyze;
pub mod edit;
pub mod engine;
pub mod locate;
pub mod lzstring;
pub mod report;
pub mod scan;
pub mod steam;
pub mod vdf;
