use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use u_forge_core::{
    EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType, EmbeddingSpace,
    lemonade::{BuiltProvider, Capability, ProviderSlot},
    queue::{InferenceQueue, InferenceQueueBuilder},
};

#[derive(Default)]
pub struct Model {
    pub inputs: Mutex<Vec<String>>,
    pub version: u8,
    pub pause: Option<(Notify, Notify)>,
}

impl Model {
    pub fn queue(self: &Arc<Self>) -> InferenceQueue {
        InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "harbor".into(),
                capability: Capability::Embedding,
                provider: ProviderSlot::Embedding(self.clone()),
                weight: 100,
            })
            .build()
    }

    fn vector(text: &str) -> Vec<f32> {
        if text.contains("floodgate") || text == "release water?" {
            vec![1., 0., 0.]
        } else if text.contains("vault") || text == "protect riches!" {
            vec![0., 1., 0.]
        } else {
            vec![0., 0., 1.]
        }
    }
}

#[async_trait::async_trait]
impl EmbeddingProvider for Model {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        self.inputs.lock().unwrap().push(text.into());
        if let Some((started, resume)) = &self.pause {
            started.notify_one();
            resume.notified().await;
        }
        anyhow::ensure!(text != "fail", "query failed");
        // The HQ fixture associates the alarm exception with the vault rule.
        if self.version == 3 && text == "alarm" {
            return Ok(Self::vector("vault"));
        }
        if text == "alarm" {
            return Ok(Self::vector("floodgate"));
        }
        Ok(Self::vector(text))
    }

    async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
        let mut vectors = texts.iter().map(|t| Self::vector(t)).collect::<Vec<_>>();
        let first = {
            let mut inputs = self.inputs.lock().unwrap();
            let first = inputs.is_empty();
            inputs.extend(texts);
            first
        };
        if first && let Some((started, resume)) = &self.pause {
            started.notify_one();
            resume.notified().await;
        }
        if self.version == 2 {
            vectors.last_mut().unwrap().fill(0.);
        }
        Ok(vectors)
    }

    fn dimensions(&self) -> anyhow::Result<usize> {
        Ok(3)
    }
    fn max_tokens(&self) -> anyhow::Result<usize> {
        Ok(2048)
    }
    fn provider_type(&self) -> EmbeddingProviderType {
        EmbeddingProviderType::Lemonade
    }
    fn model_info(&self) -> Option<EmbeddingModelInfo> {
        None
    }
    fn embedding_space(&self) -> Option<EmbeddingSpace> {
        Some(EmbeddingSpace {
            model: "harbor".into(),
            checkpoint_revision: format!("fixture:v{}", self.version),
            preprocessing: "literal:v1".into(),
            output_transform: "cosine:v1".into(),
            implementation: "fixture:v1".into(),
            dimensions: 3,
        })
    }
}
