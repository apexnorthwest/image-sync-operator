"""Operator startup: configuration file, scoping modes and leader election."""

from __future__ import annotations

import asyncio
from typing import Any

import pytest
from aiohttp import web

from conftest import StartOperator
from fakek8s import ApiClient, FakeCluster, timestamp
from harness import (
    NAMESPACE,
    OperatorProcess,
    default_config,
    imagesync,
    job_of,
    status_of,
    stays_true,
    wait_for,
)


async def _exits(operator: OperatorProcess, timeout: float = 15) -> int:
    return await operator.wait_exit(timeout)


async def test_missing_config_file_aborts_startup(cluster: FakeCluster, start_operator: StartOperator) -> None:
    operator = await start_operator(env={"IMAGE_SYNC_OPERATOR_CONFIG": "/nonexistent/config.yaml"})
    assert await _exits(operator) != 0
    assert "Failed to read config file" in operator.log


@pytest.mark.parametrize(
    "config",
    [
        pytest.param("this: [is not: valid yaml", id="malformed-yaml"),
        pytest.param("", id="empty"),
        pytest.param("cluster_scope: false\nwatched_namespaces: []\n", id="missing-skopeo"),
        pytest.param("cluster_scope: false\nskopeo: {image: x, image_pull_policy: Always}\n", id="missing-watched-namespaces"),
        pytest.param("watched_namespaces: []\nskopeo: {image: x, image_pull_policy: Always}\n", id="missing-cluster-scope"),
        pytest.param(
            "cluster_scope: maybe\nwatched_namespaces: []\nskopeo: {image: x, image_pull_policy: Always}\n",
            id="bad-cluster-scope",
        ),
        pytest.param(
            "cluster_scope: false\nwatched_namespaces: []\nskopeo: {image_pull_policy: Always}\n", id="missing-skopeo-image"
        ),
        pytest.param("cluster_scope: false\nwatched_namespaces: []\nskopeo: {image: x}\n", id="missing-pull-policy"),
    ],
)
async def test_invalid_config_aborts_startup(cluster: FakeCluster, start_operator: StartOperator, config: str) -> None:
    operator = await start_operator(config)
    assert await _exits(operator) != 0
    assert "Failed to read config file" in operator.log


async def test_operator_stays_standby_while_the_lease_api_is_down(
    cluster: FakeCluster, api: ApiClient, start_operator: StartOperator
) -> None:
    cluster.inject_fault("leases", "fetch", 503)
    cluster.inject_fault("leases", "create", 503)
    operator = await start_operator()
    await api.create("imagesyncs", NAMESPACE, imagesync())
    await stays_true(lambda: job_of(cluster) is None, duration=4, desc="no work without the lease")
    assert "Operator has become the leader" not in operator.log


async def test_namespace_scoped_operator_ignores_other_namespaces(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess
) -> None:
    await api.create("imagesyncs", "other", imagesync("alien", namespace="other"))
    await api.create("imagesyncs", NAMESPACE, imagesync("local"))
    await wait_for(lambda: job_of(cluster, "local"), desc="local job", operator=operator)
    assert job_of(cluster, "alien", "other") is None
    assert status_of(cluster, "alien", "other") == {}
    assert not any(c.namespace == "other" and c.plural == "jobs" for c in cluster.calls)


async def test_empty_watched_namespaces_defaults_to_install_namespace(
    cluster: FakeCluster, api: ApiClient, start_operator: StartOperator
) -> None:
    operator = await start_operator(default_config(watched_namespaces=[]))
    await api.create("imagesyncs", NAMESPACE, imagesync())
    await wait_for(lambda: job_of(cluster), desc="job", operator=operator)


async def test_cluster_scope_watches_every_namespace(cluster: FakeCluster, api: ApiClient, start_operator: StartOperator) -> None:
    operator = await start_operator(default_config(cluster_scope=True, watched_namespaces=[]))
    await api.create("imagesyncs", "team-a", imagesync("sync", namespace="team-a"))
    await api.create("imagesyncs", "team-b", imagesync("sync", namespace="team-b"))
    await wait_for(lambda: job_of(cluster, "sync", "team-a"), desc="team-a job", operator=operator)
    await wait_for(lambda: job_of(cluster, "sync", "team-b"), desc="team-b job", operator=operator)
    assert "cluster-scoped mode" in operator.log
    assert any(c.action == "list" and c.plural == "imagesyncs" and c.namespace is None for c in cluster.calls)


async def test_multiple_watched_namespaces_are_all_served(
    cluster: FakeCluster, api: ApiClient, start_operator: StartOperator
) -> None:
    operator = await start_operator(default_config(watched_namespaces=[NAMESPACE, "team-a", "team-b"]))
    for namespace in (NAMESPACE, "team-a", "team-b"):
        await api.create("imagesyncs", namespace, imagesync("sync", namespace=namespace))
    for namespace in (NAMESPACE, "team-a", "team-b"):
        await wait_for(
            lambda ns=namespace: job_of(cluster, "sync", ns), timeout=10, desc=f"job in {namespace}", operator=operator
        )


async def _hold_lease(api: ApiClient, holder: str, renewed: str, duration: int = 3600) -> None:
    lease: dict[str, Any] = {
        "apiVersion": "coordination.k8s.io/v1",
        "kind": "Lease",
        "metadata": {"name": "image-sync-operator", "namespace": NAMESPACE},
        "spec": {
            "holderIdentity": holder,
            "leaseDurationSeconds": duration,
            "acquireTime": renewed,
            "renewTime": renewed,
            "leaseTransitions": 0,
        },
    }
    code, body = await api.create("leases", NAMESPACE, lease)
    assert code == 200, body


async def test_operator_acquires_the_lease(cluster: FakeCluster, operator: OperatorProcess) -> None:
    await wait_for(lambda: "Operator has become the leader" in operator.log, desc="leadership", operator=operator)
    lease = cluster.stored("leases", NAMESPACE, "image-sync-operator")
    assert lease is not None
    assert lease["spec"]["holderIdentity"]


async def test_operator_continues_after_lease_renewal(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess
) -> None:
    await wait_for(lambda: "Operator has become the leader" in operator.log, desc="leadership", operator=operator)
    lease = cluster.stored("leases", NAMESPACE, "image-sync-operator")
    assert lease is not None
    renewed = lease["spec"]["renewTime"]
    for _ in range(2):
        lease = await wait_for(
            lambda: (current := cluster.stored("leases", NAMESPACE, "image-sync-operator"))
            and current["spec"]["renewTime"] != renewed
            and current,
            timeout=20,
            desc="lease renewal",
            operator=operator,
        )
        renewed = lease["spec"]["renewTime"]
    assert operator.running
    await api.create("imagesyncs", NAMESPACE, imagesync("after-renewal"))
    await wait_for(lambda: job_of(cluster, "after-renewal"), desc="job after renewal", operator=operator)


@pytest.mark.parametrize("cluster_scope", [False, True], ids=["multi-namespace", "cluster"])
async def test_operator_exits_when_leadership_is_lost(
    cluster: FakeCluster, api: ApiClient, start_operator: StartOperator, cluster_scope: bool
) -> None:
    operator = await start_operator(default_config(cluster_scope=cluster_scope, watched_namespaces=[NAMESPACE, "team-a"]))
    for namespace in (NAMESPACE, "team-a"):
        await api.create("imagesyncs", namespace, imagesync("before-loss", namespace=namespace))
        await wait_for(
            lambda ns=namespace: job_of(cluster, "before-loss", ns), desc=f"job in {namespace}", operator=operator
        )

    code, body = await api.patch(
        "leases",
        NAMESPACE,
        "image-sync-operator",
        {"spec": {"holderIdentity": "new-leader", "renewTime": timestamp(), "leaseDurationSeconds": 3600}},
    )
    assert code == 200, body
    assert await _exits(operator, timeout=30) != 0
    assert "Operator lost leadership" in operator.log

    for namespace in (NAMESPACE, "team-a"):
        await api.create("imagesyncs", namespace, imagesync("after-loss", namespace=namespace))
        assert job_of(cluster, "after-loss", namespace) is None
    lease = cluster.stored("leases", NAMESPACE, "image-sync-operator")
    assert lease is not None
    assert lease["spec"]["holderIdentity"] == "new-leader"


async def test_operator_exits_when_lease_renewal_fails(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync("before-failure"))
    await wait_for(lambda: job_of(cluster, "before-failure"), desc="job before lease failure", operator=operator)
    fault = cluster.inject_fault("leases", "update", 503)
    assert await _exits(operator, timeout=30) != 0
    assert fault.hits > 0
    assert "Unable to maintain leadership" in operator.log
    await api.create("imagesyncs", NAMESPACE, imagesync("after-failure"))
    assert job_of(cluster, "after-failure") is None


async def test_operator_exits_when_lease_renewal_stalls(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, monkeypatch: pytest.MonkeyPatch
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync("before-stall"))
    await wait_for(lambda: job_of(cluster, "before-stall"), desc="job before lease stall", operator=operator)
    original_handler = FakeCluster.__call__
    blocked = asyncio.Event()
    release = asyncio.Event()

    async def stall(fake: FakeCluster, request: web.BaseRequest) -> web.StreamResponse:
        if request.method == "PATCH" and request.path.endswith("/leases/image-sync-operator"):
            blocked.set()
            await release.wait()
        return await original_handler(fake, request)

    monkeypatch.setattr(FakeCluster, "__call__", stall)
    try:
        await asyncio.wait_for(blocked.wait(), timeout=20)
        assert await _exits(operator, timeout=10) != 0
        assert "Unable to maintain leadership" in operator.log
    finally:
        release.set()


async def test_operator_exits_when_lease_renewal_conflicts_persist(
    cluster: FakeCluster, api: ApiClient, operator: OperatorProcess, monkeypatch: pytest.MonkeyPatch
) -> None:
    await api.create("imagesyncs", NAMESPACE, imagesync("before-conflict"))
    await wait_for(lambda: job_of(cluster, "before-conflict"), desc="job before lease conflicts", operator=operator)
    original_handler = FakeCluster.__call__
    conflicts = 0

    async def conflict(fake: FakeCluster, request: web.BaseRequest) -> web.StreamResponse:
        nonlocal conflicts
        if request.method == "PATCH" and request.path.endswith("/leases/image-sync-operator"):
            conflicts += 1
            return web.json_response(
                {
                    "apiVersion": "v1",
                    "kind": "Status",
                    "status": "Failure",
                    "reason": "Conflict",
                    "message": "injected conflict",
                    "code": 409,
                },
                status=409,
            )
        return await original_handler(fake, request)

    monkeypatch.setattr(FakeCluster, "__call__", conflict)
    assert await _exits(operator, timeout=25) != 0
    assert conflicts > 0
    assert "Lease renewal is overdue" in operator.log
    await api.create("imagesyncs", NAMESPACE, imagesync("after-conflict"))
    assert job_of(cluster, "after-conflict") is None


async def test_operator_does_not_work_while_another_leader_holds_the_lease(
    cluster: FakeCluster, api: ApiClient, start_operator: StartOperator
) -> None:
    await _hold_lease(api, "some-other-operator", timestamp())
    operator = await start_operator()
    await api.create("imagesyncs", NAMESPACE, imagesync())
    await stays_true(lambda: job_of(cluster) is None and "become the leader" not in operator.log, duration=6, desc="standby")
    assert operator.running
    lease = cluster.stored("leases", NAMESPACE, "image-sync-operator")
    assert lease is not None
    assert lease["spec"]["holderIdentity"] == "some-other-operator"


@pytest.mark.slow
async def test_standby_operator_gives_up_after_lock_timeout(
    cluster: FakeCluster, api: ApiClient, start_operator: StartOperator
) -> None:
    await _hold_lease(api, "some-other-operator", timestamp())
    operator = await start_operator()
    await _exits(operator, timeout=90)
    assert "Unable to get lock during 60s" in operator.log
    assert "Operator is shutting down" in operator.log


async def test_operator_takes_over_an_expired_lease(cluster: FakeCluster, api: ApiClient, start_operator: StartOperator) -> None:
    import datetime

    long_ago = timestamp(-datetime.timedelta(hours=2))
    await _hold_lease(api, "dead-operator", long_ago, duration=30)
    operator = await start_operator()
    await api.create("imagesyncs", NAMESPACE, imagesync())
    await wait_for(lambda: job_of(cluster), desc="job after takeover", operator=operator)
    lease = cluster.stored("leases", NAMESPACE, "image-sync-operator")
    assert lease is not None
    assert lease["spec"]["holderIdentity"] != "dead-operator"
