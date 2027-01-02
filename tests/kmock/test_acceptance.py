"""Acceptance checks: secrets, cron schedule and image references are validated before any Job is created."""

from __future__ import annotations

import json

import pytest

from conftest import StartOperator
from fakek8s import ApiClient, FakeCluster
from harness import (
    GOOD_DEST,
    GOOD_SRC,
    NAMESPACE,
    OperatorProcess,
    cronjob_of,
    imagesync,
    job_of,
    nudge,
    secret,
    status_of,
    stays_true,
    wait_for,
)


async def _status(cluster: FakeCluster, operator: OperatorProcess, **expect: object) -> dict[str, object]:
    def probe() -> dict[str, object] | None:
        status = status_of(cluster)
        return status if status and all(status.get(k) == v for k, v in expect.items()) else None

    return await wait_for(probe, desc=f"status {expect}", operator=operator)


async def _rejected(cluster: FakeCluster, operator: OperatorProcess) -> dict[str, object]:
    """Wait for the acceptance verdict (skipping the transient 'configuration has changed' status)."""
    return await wait_for(
        lambda: (s := status_of(cluster)) and str(s.get("message", "")).startswith("ImageSync configuration is invalid"),
        desc="rejection verdict",
        operator=operator,
    ) and status_of(cluster)


async def _assert_no_workload(cluster: FakeCluster, seconds: float = 2) -> None:
    await stays_true(lambda: job_of(cluster) is None and cronjob_of(cluster) is None, duration=seconds, desc="no job or cronjob")


async def test_valid_minimal_spec_is_accepted(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync())
    status = await _status(cluster, operator, accepted=True)
    assert status["message"] in ("ImageSync configuration is valid", "ImageSync job is running")


@pytest.mark.parametrize(
    "source",
    [
        "registry.example.com/library/alpine:3.20",
        "registry.example.com:5000/library/alpine:latest",
        "localhost.localdomain/team/app:v1_2-3",
        "registry.example.com/library/alpine@sha256:0123456789abcdef",
    ],
)
async def test_valid_source_images(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, source: str) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(source=source))
    await _status(cluster, operator, accepted=True)


@pytest.mark.parametrize(
    "source",
    [
        "alpine:latest",
        "docker.io/alpine:latest",
        "registry.example.com/library/alpine",
        "registry.example.com/library/alpine@sha256:not-a-hex-digest",
        "https://registry.example.com/library/alpine:3",
        "registry.example.com/a/b/c:tag",
        "",
        " ",
    ],
)
async def test_invalid_source_image_is_not_accepted(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, source: str
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(source=source))
    status = await _rejected(cluster, operator)
    assert status["ready"] is False
    assert "Source image URL is invalid" in str(status["message"])
    assert "Destination image URL is invalid" not in str(status["message"])
    await _assert_no_workload(cluster)


@pytest.mark.parametrize(
    "destination",
    [
        "alpine:latest",
        "docker.io/alpine:latest",
        "mirror.example.com/library/alpine",
        "mirror.example.com/library/alpine@sha256:0123456789abcdef",
        "",
    ],
)
async def test_invalid_destination_image_is_not_accepted(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, destination: str
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(destination=destination))
    status = await _rejected(cluster, operator)
    assert "Destination image URL is invalid" in str(status["message"])
    assert "Source image URL is invalid" not in str(status["message"])
    await _assert_no_workload(cluster)


@pytest.mark.parametrize("target", ["source", "destination"])
@pytest.mark.parametrize("suffix", [";printf", "$(printf)", "`printf`", "|printf", "\n--flag"])
async def test_image_references_with_shell_syntax_are_rejected(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, target: str, suffix: str
) -> None:
    manifest = imagesync()
    manifest["spec"][target]["image"] += suffix
    await api.create("imagesyncs", NAMESPACE, manifest)
    status = await _rejected(cluster, operator)
    assert f"{target.capitalize()} image URL is invalid" in str(status["message"])
    assert job_of(cluster) is None


@pytest.mark.parametrize(
    "arguments",
    [
        "--format=oci`", "--format=oci!", "--format=oci$", "--format=oci#",
        "--format=oci(", "--format=oci)", "--format=oci;printf", "--format=oci|printf",
        "--format=oci&printf", "--format=oci\\", "--format=oci'printf", '--format=oci"printf',
        "--format=oci>output", "--format=${value}",
        "--format=oci\n--retry-times=1", "--format oci", "--", "--=oci",
    ],
)
async def test_unsafe_extra_arguments_are_rejected(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, arguments: str
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(extraSkopeoArguments=arguments))
    status = await _rejected(cluster, operator)
    assert "Extra Skopeo arguments are invalid" in str(status["message"])
    assert job_of(cluster) is None
    assert cronjob_of(cluster) is None


@pytest.mark.parametrize(
    "arguments",
    ["", "--format=oci --remove-signatures", "--src-tls-verify=false\t--dest-tls-verify=false", "--src-creds=user:pass"],
)
async def test_valid_extra_arguments_are_accepted(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, arguments: str
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(extraSkopeoArguments=arguments))
    await _status(cluster, operator, accepted=True)
    await wait_for(lambda: job_of(cluster), desc="job with valid options", operator=operator)


@pytest.mark.parametrize("ownership", ["owned", "unowned", "different-owner"])
async def test_previously_accepted_unsafe_spec_is_rejected_and_only_owned_workloads_removed(
    cluster: FakeCluster, api: ApiClient, start_operator: StartOperator, ownership: str
) -> None:
    code, created = await api.create(
        "imagesyncs", NAMESPACE, imagesync(cronSchedule="*/15 * * * *", extraSkopeoArguments="--format=oci;printf")
    )
    assert code == 200, created
    code, body = await api.patch(
        "imagesyncs",
        NAMESPACE,
        "alpine",
        {"status": {"accepted": True, "ready": True, "lastAppliedConfig": json.dumps(created["spec"]), "message": "old"}},
        sub="status",
    )
    assert code == 200, body
    for plural, kind in (("jobs", "Job"), ("cronjobs", "CronJob")):
        metadata: dict[str, object] = {"name": "imagesync-alpine"}
        if ownership != "unowned":
            metadata["ownerReferences"] = [
                {
                    "apiVersion": created["apiVersion"],
                    "kind": created["kind"],
                    "name": created["metadata"]["name"],
                    "uid": created["metadata"]["uid"] if ownership == "owned" else "different-uid",
                    "controller": True,
                }
            ]
        code, body = await api.create(
            plural, NAMESPACE, {"apiVersion": "batch/v1", "kind": kind, "metadata": metadata}
        )
        assert code == 200, body
    operator = await start_operator()
    status = await _rejected(cluster, operator)
    assert status["accepted"] is False
    assert "Extra Skopeo arguments are invalid" in str(status["message"])
    assert (job_of(cluster) is None) is (ownership == "owned")
    assert (cronjob_of(cluster) is None) is (ownership == "owned")
    if ownership != "owned":
        assert "its owner does not match" in operator.log


@pytest.mark.parametrize("schedule", ["*/15 * * * *", "0 3 * * *", "@hourly", "@daily", "0 3 * * MON"])
async def test_valid_cron_schedule(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, schedule: str) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(cronSchedule=schedule))
    await _status(cluster, operator, accepted=True)


@pytest.mark.parametrize("schedule", ["banana", "* * *", "every day", "", "@sometimes"])
async def test_invalid_cron_schedule_is_not_accepted(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, schedule: str
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(cronSchedule=schedule))
    status = await _rejected(cluster, operator)
    assert "Cron schedule is invalid" in str(status["message"])
    await _assert_no_workload(cluster)


async def test_missing_source_secret(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(source_secret="src-creds"))
    status = await _rejected(cluster, operator)
    assert "Source secret error: Source secret src-creds does not exist" in str(status["message"])
    assert "Destination secret" not in str(status["message"])
    await _assert_no_workload(cluster)


async def test_missing_destination_secret(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(dest_secret="dst-creds"))
    status = await _rejected(cluster, operator)
    assert "Destination secret error: Destination secret dst-creds does not exist" in str(status["message"])
    assert "Source secret" not in str(status["message"])
    await _assert_no_workload(cluster)


@pytest.mark.parametrize("which", ["source", "destination"])
async def test_secret_of_wrong_type_is_not_accepted(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, which: str
) -> None:
    await api.create("secrets", NAMESPACE, secret("creds", type_="Opaque"))
    kwargs = {"source_secret" if which == "source" else "dest_secret": "creds"}
    await api.create("imagesyncs", NAMESPACE, imagesync(**kwargs))
    status = await _rejected(cluster, operator)
    label = "Source" if which == "source" else "Destination"
    assert f"{label} secret creds is not of type kubernetes.io/dockerconfigjson" in str(status["message"])
    await _assert_no_workload(cluster)


async def test_secret_in_other_namespace_does_not_count(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    await api.create("secrets", "other", secret("creds", namespace="other"))
    await api.create("imagesyncs", NAMESPACE, imagesync(source_secret="creds"))
    status = await _rejected(cluster, operator)
    assert "does not exist" in str(status["message"])


async def test_all_problems_are_reported_together(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    await api.create("secrets", NAMESPACE, secret("wrong", type_="Opaque"))
    manifest = imagesync(source="nope", destination="nope", source_secret="missing", dest_secret="wrong", cronSchedule="banana")
    await api.create("imagesyncs", NAMESPACE, manifest)
    status = await _rejected(cluster, operator)
    message = str(status["message"])
    assert message.startswith("ImageSync configuration is invalid: ")
    for fragment in (
        "Source secret error: Source secret missing does not exist",
        "Destination secret error: Destination secret wrong is not of type kubernetes.io/dockerconfigjson",
        "Cron schedule is invalid",
        "Source image URL is invalid",
        "Destination image URL is invalid",
    ):
        assert fragment in message
    await _assert_no_workload(cluster)


async def test_valid_secrets_are_accepted(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    await api.create("secrets", NAMESPACE, secret("src-creds"))
    await api.create("secrets", NAMESPACE, secret("dst-creds"))
    await api.create("imagesyncs", NAMESPACE, imagesync(source_secret="src-creds", dest_secret="dst-creds"))
    await _status(cluster, operator, accepted=True)
    await wait_for(lambda: job_of(cluster), desc="job", operator=operator)


async def test_creating_the_missing_secret_lets_the_sync_proceed(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(source_secret="late-creds"))
    await _rejected(cluster, operator)
    await api.create("secrets", NAMESPACE, secret("late-creds"))
    await nudge(api)
    await _status(cluster, operator, accepted=True)
    await wait_for(lambda: job_of(cluster), desc="job", operator=operator)


@pytest.mark.slow
async def test_unaccepted_sync_is_rechecked_periodically(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    """No nudge here: the operator itself must retry the acceptance checks (every 30s)."""
    await api.create("imagesyncs", NAMESPACE, imagesync(dest_secret="late-creds"))
    await _rejected(cluster, operator)
    await api.create("secrets", NAMESPACE, secret("late-creds"))
    await _status(cluster, operator, accepted=True)
    await wait_for(lambda: job_of(cluster), timeout=15, desc="job", operator=operator)


async def test_invalid_spec_can_be_fixed_by_editing_it(cluster: FakeCluster, api: ApiClient, operator: OperatorProcess) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync(source="broken"))
    await _rejected(cluster, operator)
    await api.patch("imagesyncs", NAMESPACE, "alpine", {"spec": {"source": {"image": GOOD_SRC}}})
    await _status(cluster, operator, accepted=True)
    await wait_for(lambda: job_of(cluster), desc="job", operator=operator)


async def test_valid_spec_edited_to_invalid_is_not_accepted(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync())
    await wait_for(lambda: job_of(cluster), desc="job", operator=operator)
    await api.patch("imagesyncs", NAMESPACE, "alpine", {"spec": {"destination": {"image": "nope"}}})
    status = await _rejected(cluster, operator)
    assert "Destination image URL is invalid" in str(status["message"])
    assert status["ready"] is False
    assert GOOD_DEST not in str(status["lastAppliedConfig"])
