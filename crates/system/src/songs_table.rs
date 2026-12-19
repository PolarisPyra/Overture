//! Column layout and sort order of the songs table.

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

/// Narrowest a column gets, in pixels.
pub const MIN_COLUMN_WIDTH: f32 = 56.0;

/// A column of the songs table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SongColumn {
    /// Cover and title, always shown.
    Title,
    /// Track artist.
    Artist,
    /// Album title.
    Album,
    /// Album artist.
    AlbumArtist,
    /// First genre.
    Genre,
    /// Release year.
    Year,
    /// Disc and track number.
    Track,
    /// Length.
    Duration,
    /// Times played to the end.
    Plays,
    /// When the file first appeared.
    Added,
    /// The user's star rating.
    Rating,
}

impl SongColumn {
    /// Every column, in the default order.
    pub const ALL: [Self; 11] = [
        Self::Title,
        Self::Artist,
        Self::Album,
        Self::Genre,
        Self::Year,
        Self::Duration,
        Self::AlbumArtist,
        Self::Track,
        Self::Plays,
        Self::Added,
        Self::Rating,
    ];

    /// The header text.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Album => "Album",
            Self::AlbumArtist => "Album artist",
            Self::Genre => "Genre",
            Self::Year => "Year",
            Self::Track => "Track",
            Self::Duration => "Time",
            Self::Plays => "Plays",
            Self::Added => "Added",
            Self::Rating => "Rating",
        }
    }

    /// Whether values are numbers, aligned to the right edge.
    #[must_use]
    pub fn numeric(self) -> bool {
        matches!(
            self,
            Self::Year | Self::Track | Self::Duration | Self::Plays | Self::Added
        )
    }

    /// Share of the table width a new layout gives the column.
    fn default_width(self) -> f32 {
        match self {
            Self::Title => 420.0,
            Self::Artist | Self::AlbumArtist => 240.0,
            Self::Album => 280.0,
            Self::Genre => 160.0,
            Self::Added | Self::Rating => 120.0,
            Self::Year | Self::Track | Self::Duration | Self::Plays => 80.0,
        }
    }

    /// Whether a new layout shows the column.
    fn shown_by_default(self) -> bool {
        matches!(
            self,
            Self::Title | Self::Artist | Self::Album | Self::Genre | Self::Year | Self::Duration
        )
    }
}

/// One column's place in the table.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnLayout {
    /// Which column.
    pub column: SongColumn,
    /// Relative width; columns share the table width in proportion.
    pub width: f32,
    /// Whether the column is shown.
    pub visible: bool,
}

/// The column the table is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongSort {
    /// Sorted column.
    pub column: SongColumn,
    /// Whether the largest values come first.
    pub descending: bool,
}

/// Column order, widths, visibility and sort of the songs table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SongTable {
    /// Every column once, in display order, hidden ones included.
    pub columns: Vec<ColumnLayout>,
    /// The sort, or `None` for library order.
    pub sort: Option<SongSort>,
}

impl Default for SongTable {
    fn default() -> Self {
        Self {
            columns: SongColumn::ALL
                .iter()
                .map(|&column| ColumnLayout {
                    column,
                    width: column.default_width(),
                    visible: column.shown_by_default(),
                })
                .collect(),
            sort: None,
        }
    }
}

impl SongTable {
    /// Repairs a layout read from disk.
    ///
    /// Drops repeated columns, appends missing ones hidden, keeps the title
    /// shown, and resets widths that are not finite or are too small.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        let mut seen = Vec::with_capacity(SongColumn::ALL.len());
        self.columns.retain(|layout| {
            let fresh = !seen.contains(&layout.column);
            seen.push(layout.column);
            fresh
        });
        for column in SongColumn::ALL {
            if !seen.contains(&column) {
                self.columns.push(ColumnLayout {
                    column,
                    width: column.default_width(),
                    visible: false,
                });
            }
        }
        for layout in &mut self.columns {
            if !layout.width.is_finite() || layout.width < MIN_COLUMN_WIDTH {
                layout.width = layout.column.default_width();
            }
            if layout.column == SongColumn::Title {
                layout.visible = true;
            }
        }
        self
    }

    /// The shown columns, in order.
    pub fn visible(&self) -> impl Iterator<Item = ColumnLayout> + '_ {
        self.columns.iter().copied().filter(|layout| layout.visible)
    }

    /// Moves `dragged` to where `target` is.
    ///
    /// Dropping on a column to the right places it after that column;
    /// dropping on one to the left places it before.
    pub fn move_column(&mut self, dragged: SongColumn, target: SongColumn) {
        let Some(from) = self.position(dragged) else {
            return;
        };
        let Some(to) = self.position(target) else {
            return;
        };
        if from != to {
            let layout = self.columns.remove(from);
            self.columns.insert(to, layout);
        }
    }

    /// Shows or hides `column`; the title stays shown.
    pub fn toggle(&mut self, column: SongColumn) {
        if column == SongColumn::Title {
            return;
        }
        if let Some(layout) = self
            .columns
            .iter_mut()
            .find(|layout| layout.column == column)
        {
            layout.visible = !layout.visible;
        }
    }

    /// Sets the relative widths of two columns.
    pub fn resize(&mut self, left: (SongColumn, f32), right: (SongColumn, f32)) {
        for (column, width) in [left, right] {
            if let Some(layout) = self
                .columns
                .iter_mut()
                .find(|layout| layout.column == column)
            {
                layout.width = width.max(MIN_COLUMN_WIDTH);
            }
        }
    }

    /// Cycles `column` through ascending, descending, and unsorted.
    pub fn cycle_sort(&mut self, column: SongColumn) {
        self.sort = match self.sort {
            Some(sort) if sort.column == column && !sort.descending => Some(SongSort {
                column,
                descending: true,
            }),
            Some(sort) if sort.column == column => None,
            _ => Some(SongSort {
                column,
                descending: false,
            }),
        };
    }

    fn position(&self, column: SongColumn) -> Option<usize> {
        self.columns
            .iter()
            .position(|layout| layout.column == column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(table: &SongTable) -> Vec<SongColumn> {
        table.columns.iter().map(|layout| layout.column).collect()
    }

    #[test]
    fn moving_right_lands_after_the_target() {
        let mut table = SongTable::default();
        table.move_column(SongColumn::Title, SongColumn::Album);
        assert_eq!(
            order(&table)[..3],
            [SongColumn::Artist, SongColumn::Album, SongColumn::Title]
        );
        table.move_column(SongColumn::Title, SongColumn::Artist);
        assert_eq!(
            order(&table)[..3],
            [SongColumn::Title, SongColumn::Artist, SongColumn::Album]
        );
    }

    #[test]
    fn sort_cycles_through_three_states() {
        let mut table = SongTable::default();
        table.cycle_sort(SongColumn::Year);
        assert_eq!(
            table.sort,
            Some(SongSort {
                column: SongColumn::Year,
                descending: false
            })
        );
        table.cycle_sort(SongColumn::Year);
        assert_eq!(
            table.sort,
            Some(SongSort {
                column: SongColumn::Year,
                descending: true
            })
        );
        table.cycle_sort(SongColumn::Year);
        assert_eq!(table.sort, None);
        table.cycle_sort(SongColumn::Year);
        table.cycle_sort(SongColumn::Album);
        assert_eq!(
            table.sort,
            Some(SongSort {
                column: SongColumn::Album,
                descending: false
            })
        );
    }

    #[test]
    fn normalizing_repairs_a_damaged_layout() {
        let damaged = SongTable {
            columns: vec![
                ColumnLayout {
                    column: SongColumn::Album,
                    width: f32::NAN,
                    visible: true,
                },
                ColumnLayout {
                    column: SongColumn::Album,
                    width: 100.0,
                    visible: false,
                },
                ColumnLayout {
                    column: SongColumn::Title,
                    width: 300.0,
                    visible: false,
                },
            ],
            sort: None,
        };
        let table = damaged.normalized();
        assert_eq!(table.columns.len(), SongColumn::ALL.len());
        assert_eq!(table.columns[0].column, SongColumn::Album);
        assert!(table.columns[0].width >= MIN_COLUMN_WIDTH);
        assert!(table.columns[1].visible, "the title is always shown");
        table
            .columns
            .iter()
            .skip(2)
            .for_each(|layout| assert!(!layout.visible));
    }

    #[test]
    fn the_title_cannot_be_hidden() {
        let mut table = SongTable::default();
        table.toggle(SongColumn::Title);
        assert!(
            table
                .visible()
                .any(|layout| layout.column == SongColumn::Title)
        );
        table.toggle(SongColumn::Genre);
        assert!(
            !table
                .visible()
                .any(|layout| layout.column == SongColumn::Genre)
        );
    }
}
