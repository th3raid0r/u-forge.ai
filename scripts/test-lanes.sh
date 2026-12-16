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
# Preserve the original single-process path for diagnosis.
[[ $threads != 1 ]] || exec "$@"
shift 2

# Let libtest apply the original skips / literal substring before partitioning.
# Never pass an empty group to --exact: no filters means run everything.
selected=$("$binary" --list --format terse "$@")
live=() fixtures=() parallel=()
while IFS= read -r entry; do
    [[ -n $entry ]] || continue
    [[ $entry == *': test' ]] || { echo "Unexpected libtest entry: $entry" >&2; exit 1; }
    name=${entry%: test}
    case $name in
        # Live tests, including callers outside the Lemonade namespace.
        ai::*::test_lemonade_embed_batch|ai::*::test_lemonade_provider_connect_and_dimensions|\
        ai::*::test_lemonade_transcribe_*|*via_provider_factory*|*two_transcription_workers_compete*|\
        lemonade::catalog::tests::test_catalog_discover|lemonade::chat::tests::test_chat_request_*|\
        lemonade::embedding_identity::tests::owned_*|lemonade::load::tests::test_load_embeddinggemma_*|\
        lemonade::provider_factory::tests::exact_dynamic_flm_embed_gemma_query|\
        lemonade::provider_factory::tests::test_build_embedding_provider|\
        lemonade::tts::tests::test_tts_returns_audio_bytes)
            live+=("$name") ;;
        # Serial offline fixtures: shared port selection, tracing subscribers,
        # and loopback tests that need an uncontended process-wide serving owner.
        lemonade::embedded::tests::owned_process_retries_ports_*|\
        lemonade::embedded::tests::shutdown_escalates_only_the_owned_child|\
        lemonade::embedded::tests::shutdown_terminates_backend_descendants|\
        lemonade::embedded::tests::unexpected_post_readiness_exit_is_detected|\
        app_view::graph_refresh_tests::*|ingest::embedding::tests::*|\
        queue::dispatch::tests::bulk_demand_*|queue::retrieval_tests::a_waiting_generation_*|\
        *::exact_saver_retrieval_pulls_only_selected_ids_and_dispatches_on_selected_backend|\
        *::portable_retrieval_pulls_only_selected_ids_and_dispatches_on_enabled_backend|\
        *::automatic_retrieval_provisions_and_serves_on_the_same_concrete_backend|\
        *::desktop_reactivates_evicted_weights_and_resumes_pending_search|\
        *::saving_hq_model_replaces_a_full_old_index_and_resumes_search|\
        *::activation_can_index_a_new_width_without_manual_repair_or_restart|\
        *::shared_profile_replaces_verified_queues_live_and_rechecks_on_restart|\
        *::live_profile_drives_reload_external_detection_and_serialization|\
        *::transcription_multipart_explicitly_asks_for_json)
            fixtures+=("$name") ;;
        *) parallel+=("$name") ;;
    esac
done <<< "$selected"

if ((${#live[@]} + ${#fixtures[@]} == 0)); then
    offline "$binary" --test-threads="$threads" "$@"
fi

# Keep the libtest streams intact. Show live progress immediately and drain
# both offline logs even when another lane fails.
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
trap 'kill $(jobs -pr) 2>/dev/null || :; wait; exit 130' INT TERM HUP
pids=()
if ((${#fixtures[@]})); then
    offline "$binary" --test-threads=1 --exact -- "${fixtures[@]}" >"$logs/fixtures" 2>&1 &
    pids+=("$!")
fi
if ((${#parallel[@]})); then
    offline "$binary" --test-threads="$threads" --exact -- "${parallel[@]}" >"$logs/parallel" 2>&1 &
    pids+=("$!")
fi
printf 'test lanes: %d live, %d fixtures, %d parallel\n' "${#live[@]}" "${#fixtures[@]}" "${#parallel[@]}"
if ((${#live[@]})); then
    "$binary" --test-threads=1 --exact -- "${live[@]}" &
    pids+=("$!")
fi
status=0
for pid in "${pids[@]}"; do
    wait "$pid" || status=$?
done
for log in "$logs"/*; do
    [[ ! -f $log ]] || cat "$log"
done
exit "$status"
