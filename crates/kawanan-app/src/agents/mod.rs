//! The research desk: personas, prompts, the swarm and the news-sentiment agent.
pub mod news;
pub mod personas;
pub mod prompts;
pub mod swarm;

pub use news::{NewsHit, NewsSearch, NewsSentimentAgent, SentimentReport, SentimentStatus};
pub use personas::{PERSONAS, Persona, get_persona};
pub use swarm::{AgentReport, Swarm, SwarmEvent, parse_strategies};
