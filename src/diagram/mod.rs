//! Database structure as a drawing and as text: read from a server or from DBML, placed, compared, exported.
//! Nothing here knows about the window, and nothing here changes a database.

pub mod changes;
pub mod claude;
pub mod dbml;
pub mod drawing;
pub mod edit;
pub mod layout;
pub mod model;
pub mod picture;
pub mod read;
pub mod sql;
pub mod sql_file;
pub mod store;
pub mod summary;
pub mod types;
