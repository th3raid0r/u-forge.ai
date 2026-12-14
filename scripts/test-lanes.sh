#!/usr/bin/env bash
# Cargo target runner, once per libtest binary. Cargo still owns compilation,
# working directories, library paths, binary order and doctests.
set -euo pipefail
# Strip the owned connection only after Cargo's build (changing provisioning
# variables on Cargo itself would invalidate the desktop build script).
offline() {
    unset LEMONADE_URL LEMONADE_API_KEY LEMONADE_ADMIN_API_KEY UFORGE_TEST_OWNED_LEMOND_PID
    unset UFORGE_TEST_{FLM,WHISPERCPP,KOKORO}_SPEECH UFORGE_REQUIRE_EMBEDDED_LEMONADE
    export UFORGE_SKIP_EMBEDDED_LEMONADE=1 UFORGE_INTEGRATION_TESTS=skip UFORGE_TEST_OFFLINE_LANE=1
    exec "$@"
}

# Rustdoc also uses the target runner for standalone doctest executables.
[[ ${2:-} == --test-threads=* ]] || offline "$@"
binary=$1
threads=${2#--test-threads=}
shift 2

# Let libtest apply the original skips / literal substring before partitioning.
# Never pass an empty group to --exact: no filters means run everything.
selected=$("$binary" --list --format terse "$@")
serial=() parallel=()
while IFS= read -r entry; do
    [[ -n $entry ]] || continue
    [[ $entry == *': test' ]] || { echo "Unexpected libtest entry: $entry" >&2; exit 1; }
    name=${entry%: test}
    case $name in
        # Live tests, including callers outside the Lemonade namespace.
        *::test_lemonade_*|*via_provider_factory*|*two_transcription_workers_compete*|\
        lemonade::catalog::tests::test_catalog_discover|lemonade::chat::tests::test_chat_request_*|\
        lemonade::embedding_identity::tests::owned_*|lemonade::load::tests::test_load_embeddinggemma_*|\
        lemonade::provider_factory::tests::exact_dynamic_flm_embed_gemma_query|\
        lemonade::provider_factory::tests::test_build_embedding_provider|\
        lemonade::tts::tests::test_tts_returns_audio_bytes)
            serial+=("$name") ;;
        # Graph refresh measures tracing events; concurrent subscriber changes
        # lose events. Loopback fixtures below need an uncontended serving owner.
        app_view::graph_refresh_tests::*|ingest::embedding::tests::*|\
        queue::dispatch::tests::bulk_demand_*|queue::retrieval_tests::a_waiting_generation_*|\
        *::exact_saver_retrieval_pulls_only_selected_ids_and_dispatches_on_selected_backend|\
        *::desktop_reactivates_evicted_weights_and_resumes_pending_search|\
        *::shared_profile_replaces_verified_queues_live_and_rechecks_on_restart|\
        *::live_profile_drives_reload_external_detection_and_serialization|\
        *::transcription_multipart_explicitly_asks_for_json)
            serial+=("$name") ;;
        *) parallel+=("$name") ;;
    esac
done <<< "$selected"

workers_cmd=("$binary" --test-threads="$threads" --exact -- "${parallel[@]}")

if ((${#serial[@]} == 0)); then
    ((${#parallel[@]})) || exec "$binary" --test-threads="$threads" "$@"
    offline "${workers_cmd[@]}"
fi

# Keep the two libtest streams intact, including the Make summary lines.
log=$(mktemp)
trap 'rm -f "$log"' EXIT
trap 'kill $(jobs -pr) 2>/dev/null || :; wait; exit 130' INT TERM HUP
status=0
workers=
"$binary" --test-threads=1 --exact -- "${serial[@]}" &
owner=$!
if ((${#parallel[@]} && threads > 1)); then
    offline "${workers_cmd[@]}" >"$log" 2>&1 &
    workers=$!
fi
wait "$owner" || status=$?
if [[ -n $workers ]]; then
    wait "$workers" || status=$?
    cat "$log"
elif ((${#parallel[@]})); then
    (offline "${workers_cmd[@]}") || status=$?
fi
exit "$status"
