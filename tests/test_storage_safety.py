"""Saving must never lose ring configurations."""

import json
import threading
from datetime import timedelta
from uuid import uuid4

import pytest

from sipring.models import RingConfigCreate, RingEvent, utc_now
from sipring.storage import ConfigStorage, EventStorage, StorageError


def make_config(name: str) -> RingConfigCreate:
    return RingConfigCreate(
        name=name, sip_user="**610", sip_server="192.168.1.100", caller_name="Door"
    )


def make_event(name: str, **kwargs) -> RingEvent:
    return RingEvent(config_id=uuid4(), config_name=name, duration=1, **kwargs)


def test_concurrent_saves_keep_all_configs(tmp_path):
    path = str(tmp_path / "config.json")
    errors = []

    def create_many(worker: int) -> None:
        # One instance per thread, like several nodes on one data directory
        storage = ConfigStorage(path)
        try:
            for i in range(10):
                storage.create_config(make_config(f"ring {worker} {i}"))
        except Exception as e:
            errors.append(e)

    threads = [threading.Thread(target=create_many, args=(w,)) for w in range(4)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()

    assert errors == []
    names = {c.name for c in ConfigStorage(path).list_configs()}
    assert names == {f"ring {w} {i}" for w in range(4) for i in range(10)}


def test_failed_save_keeps_the_old_file(tmp_path):
    path = tmp_path / "config.json"
    storage = ConfigStorage(str(path))
    storage.create_config(make_config("Front door"))
    before = path.read_text()

    unserializable = {"configs": []}
    unserializable["configs"].append(unserializable)
    with pytest.raises(ValueError):
        storage._write_data(unserializable)

    assert path.read_text() == before


def test_damaged_file_is_not_overwritten(tmp_path):
    path = tmp_path / "config.json"
    path.write_text('{"configs": [{"name": "Front door"')

    with pytest.raises(StorageError):
        ConfigStorage(str(path)).create_config(make_config("Back door"))

    assert path.read_text() == '{"configs": [{"name": "Front door"'


def test_empty_file_can_be_used_again(tmp_path):
    path = tmp_path / "config.json"
    path.write_text("")

    ConfigStorage(str(path)).create_config(make_config("Front door"))

    assert [c["name"] for c in json.loads(path.read_text())["configs"]] == ["Front door"]


def test_save_keeps_the_file_mode(tmp_path):
    path = tmp_path / "config.json"
    path.write_text('{"configs": []}')
    path.chmod(0o640)

    ConfigStorage(str(path)).create_config(make_config("Front door"))

    assert path.stat().st_mode & 0o777 == 0o640


def test_changes_from_another_node_are_visible(tmp_path):
    path = str(tmp_path / "config.json")
    node_a, node_b = ConfigStorage(path), ConfigStorage(path)
    assert node_a.list_configs() == []

    node_b.create_config(make_config("Front door"))

    assert [c.name for c in node_a.list_configs()] == ["Front door"]


def test_events_added_during_a_prune_are_kept(tmp_path):
    path = tmp_path / "events.jsonl"
    stop = threading.Event()

    def prune_all_the_time() -> None:
        storage = EventStorage(str(path))
        while not stop.is_set():
            storage.append_event(make_event("old", timestamp=utc_now() - timedelta(days=400)))
            storage.prune_events()

    def append_many(worker: int) -> None:
        storage = EventStorage(str(path))
        for i in range(50):
            storage.append_event(make_event(f"{worker}-{i}"))

    pruner = threading.Thread(target=prune_all_the_time)
    writers = [threading.Thread(target=append_many, args=(w,)) for w in range(3)]
    for t in [pruner, *writers]:
        t.start()
    for t in writers:
        t.join()
    stop.set()
    pruner.join()

    events, _ = EventStorage(str(path)).list_events(limit=100000)
    names = {e.config_name for e in events} - {"old"}
    assert names == {f"{w}-{i}" for w in range(3) for i in range(50)}
