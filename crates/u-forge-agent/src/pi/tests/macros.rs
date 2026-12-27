use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_starts_are_per_tree_not_model_turns() -> Result<()> {
    let (_dir, graph) = world()?;
    let plugin = native()?;
    let read = Arc::new(saved::GraphRead::new(graph.clone(), graph.ontology()));
    for n in [41, 128, 129, 1, 1000, 1] {
        let result = saved::execute(
            plugin.clone(),
            vec![read.clone()],
            format!(
                "let nodes = 0; for (let i=0; i<{n}; i++) {{
                const reply = await tools.read({{op:'stats'}});
                nodes += JSON.parse(reply.content[0].text).nodes;
             }} return nodes;"
            ),
        )
        .await?;
        let details = result.details.context("missing plugin summary")?;
        let calls = details["calls"]
            .as_array()
            .context("missing native calls")?;
        assert_eq!(calls.len(), n.min(128), "n={n}: {}", details["error"]);
        assert!(
            calls
                .iter()
                .all(|c| c["name"] == "read" && c["status"] == "done")
        );
        assert_eq!(result.is_error, n > 128);
        if n > 128 {
            assert!(
                details["error"]
                    .as_str()
                    .unwrap()
                    .contains("tool call budget exceeded (128 total / 8 active)"),
                "{details}"
            );
            assert!(details["result"].is_null());
        } else {
            assert_eq!(details["result"], n);
        }
    }
    Ok(())
}
