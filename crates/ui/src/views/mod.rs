//! Pages shown in the main window.

// Rust guideline compliant 2026-10-09

mod albums;
mod artists;
mod composers;
mod favorites;
mod folders;
mod genres;
mod health;
mod home;
mod library_pages;
mod lyrics;
pub mod mixes;
pub mod page;
mod playlists;
mod settings;
mod stats;
pub mod track_table;
mod years;

pub use albums::AlbumsView;
pub use artists::ArtistsView;
pub use composers::ComposersView;
pub use favorites::FavoritesView;
pub use folders::FoldersView;
pub use genres::GenresView;
pub use health::HealthView;
pub use home::HomePage;
pub use library_pages::LibraryPage;
pub use lyrics::LyricsView;
pub use playlists::PlaylistsView;
pub use stats::StatsView;
pub use years::YearsView;
