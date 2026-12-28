//! Animation graphs as files that are open in an editor.

use animation_core::AnimError;
use animation_core::graph_def::GraphDef;
use studio_ui::document::Format;

pub struct GraphFormat;

pub type Document = studio_ui::document::Document<GraphFormat>;

impl Format for GraphFormat {
    type Content = GraphDef;
    type Error = AnimError;

    fn read(text: &str) -> Result<GraphDef, AnimError> {
        GraphDef::from_json(text)
    }

    fn write(graph: &GraphDef) -> Result<String, AnimError> {
        graph.to_json()
    }

    /// Without what kind of error it is.
    fn words(error: &AnimError) -> String {
        match error {
            AnimError::InvalidInput(why) | AnimError::MalformedFormat(why) => why.clone(),
            other => other.to_string(),
        }
    }

    fn describe() -> String {
        animation_core::graph_def::DESCRIPTION.to_owned()
    }
}
