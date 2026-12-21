"""JSON file storage with file locking for NFS safety."""

import fcntl
import json
import logging
import os
import shutil
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from functools import wraps
from typing import Optional
from uuid import UUID

from pydantic import ValidationError

from .config import get_settings
from .models import RingConfig, RingConfigCreate, RingConfigUpdate, RingEvent

logger = logging.getLogger(__name__)


class StorageError(Exception):
    """Storage operation error."""
    pass


class ConfigNotFoundError(StorageError):
    """Configuration not found."""
    pass


def validation_message(error: ValidationError) -> str:
    """One readable line for the API and the web UI."""
    return "; ".join(
        f"{'.'.join(str(part) for part in e['loc'])}: {e['msg']}" for e in error.errors()
    )


@contextmanager
def exclusive_lock(file_path: str):
    """Hold the lock for a whole read-change-write cycle on a data file.

    The lock is on a separate file, because saving replaces the data file and
    a lock on the old file would not stop the next writer.
    """
    dir_path = os.path.dirname(file_path)
    if dir_path:
        os.makedirs(dir_path, exist_ok=True)
    with open(f"{file_path}.lock", "a") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(lock.fileno(), fcntl.LOCK_UN)


def replace_file(file_path: str, content: str) -> None:
    """Save a data file in one step. Call with the lock held."""
    tmp_path = f"{file_path}.tmp"
    try:
        with open(tmp_path, "w") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        if os.path.exists(file_path):
            shutil.copymode(file_path, tmp_path)
        os.replace(tmp_path, file_path)
    except BaseException:
        if os.path.exists(tmp_path):
            os.unlink(tmp_path)
        raise


def _locked(method):
    """Run a storage method under the exclusive lock of its file."""
    @wraps(method)
    def wrapper(self, *args, **kwargs):
        with exclusive_lock(self.file_path):
            return method(self, *args, **kwargs)
    return wrapper


class ConfigStorage:
    """JSON file storage for ring configurations."""

    def __init__(self, file_path: Optional[str] = None):
        self.file_path = file_path or get_settings().config_file
        self._cache: Optional[list[RingConfig]] = None
        self._cache_version: Optional[tuple[int, int, int]] = None

    def _invalidate_cache(self) -> None:
        self._cache = None

    def _file_version(self) -> Optional[tuple[int, int, int]]:
        """Changes with every save, also when another node saved the file."""
        try:
            stat = os.stat(self.file_path)
        except FileNotFoundError:
            return None
        return (stat.st_ino, stat.st_mtime_ns, stat.st_size)

    def _load(self) -> dict:
        """Read the config file. A missing or empty file has no configs."""
        try:
            with open(self.file_path) as f:
                content = f.read()
        except FileNotFoundError:
            content = ""
        return json.loads(content) if content.strip() else {"configs": []}

    def _read_data(self) -> dict:
        """Read data for display. Saving replaces the file, so no lock is needed."""
        try:
            return self._load()
        except json.JSONDecodeError:
            logger.error(f"Invalid JSON in {self.file_path}, showing no configurations")
            return {"configs": []}

    def _read_data_for_update(self) -> dict:
        """Read data that will be saved again. Never treat a damaged file as empty."""
        try:
            return self._load()
        except json.JSONDecodeError as e:
            raise StorageError(
                f"Config file is damaged, not saving to keep its content: {e}"
            ) from e

    def _write_data(self, data: dict) -> None:
        """Save the configurations. Call with the lock held."""
        replace_file(self.file_path, json.dumps(data, indent=2, default=str))

    def _config_from_dict(self, data: dict) -> RingConfig:
        """Convert dict to RingConfig with proper type handling."""
        # Parse datetime fields
        for field in ['created_at', 'last_ring_at']:
            if data.get(field) and isinstance(data[field], str):
                data[field] = datetime.fromisoformat(data[field])

        # Parse UUID
        if 'id' in data and isinstance(data['id'], str):
            data['id'] = UUID(data['id'])

        return RingConfig(**data)

    def list_configs(self) -> list[RingConfig]:
        """List all configurations (cached in memory until the file changes)."""
        version = self._file_version()
        if self._cache is not None and version == self._cache_version:
            return list(self._cache)
        data = self._read_data()
        configs = [self._config_from_dict(c) for c in data.get("configs", [])]
        self._cache = configs
        self._cache_version = version
        return list(configs)

    def get_config(self, id_or_slug: str) -> RingConfig:
        """Get configuration by UUID or slug."""
        configs = self.list_configs()

        # Try UUID first
        try:
            target_id = UUID(id_or_slug)
            for config in configs:
                if config.id == target_id:
                    return config
        except ValueError:
            pass  # Not a UUID, try slug

        # Try slug
        for config in configs:
            if config.slug == id_or_slug:
                return config

        raise ConfigNotFoundError(f"Config not found: {id_or_slug}")

    @_locked
    def create_config(self, config_data: RingConfigCreate) -> RingConfig:
        """Create a new configuration."""
        from .models import slugify

        data = self._read_data_for_update()
        configs = data.get("configs", [])

        # Generate slug if not provided
        new_slug = config_data.slug or slugify(config_data.name)

        # Check for slug uniqueness
        for existing in configs:
            if existing.get('slug') == new_slug:
                raise StorageError(f"Slug already exists: {new_slug}")

        # Create new config - exclude slug from dump and pass it separately
        config_dict = config_data.model_dump(exclude={'slug'})
        config = RingConfig(**config_dict, slug=new_slug)

        configs.append(config.model_dump(mode='json'))
        data["configs"] = configs
        self._write_data(data)
        self._invalidate_cache()

        logger.info(f"Created config: {config.id} ({config.name})")
        return config

    @_locked
    def update_config(self, id_or_slug: str, update_data: RingConfigUpdate) -> RingConfig:
        """Update an existing configuration."""
        data = self._read_data_for_update()
        configs = data.get("configs", [])

        # Find config
        config_idx = None
        target_id = None

        try:
            target_id = UUID(id_or_slug)
        except ValueError:
            pass

        for idx, c in enumerate(configs):
            c_id = UUID(c['id']) if isinstance(c['id'], str) else c['id']
            if (target_id and c_id == target_id) or c.get('slug') == id_or_slug:
                config_idx = idx
                break

        if config_idx is None:
            raise ConfigNotFoundError(f"Config not found: {id_or_slug}")

        # Apply updates
        existing = configs[config_idx]
        update_dict = update_data.model_dump(exclude_unset=True)

        # Check the complete result before saving. One bad value in the file
        # would make the whole list unreadable.
        try:
            config = self._config_from_dict({**existing, **update_dict})
        except ValidationError as e:
            raise StorageError(validation_message(e)) from e

        # Check slug uniqueness if changing
        if 'slug' in update_dict and config.slug != existing.get('slug'):
            for i, c in enumerate(configs):
                if i != config_idx and c.get('slug') == config.slug:
                    raise StorageError(f"Slug already exists: {config.slug}")

        existing.update(config.model_dump(mode='json'))
        data["configs"] = configs
        self._write_data(data)
        self._invalidate_cache()

        logger.info(f"Updated config: {config.id}")
        return config

    @_locked
    def delete_config(self, id_or_slug: str) -> None:
        """Delete a configuration."""
        data = self._read_data_for_update()
        configs = data.get("configs", [])

        target_id = None
        try:
            target_id = UUID(id_or_slug)
        except ValueError:
            pass

        new_configs = []
        found = False

        for c in configs:
            c_id = UUID(c['id']) if isinstance(c['id'], str) else c['id']
            if (target_id and c_id == target_id) or c.get('slug') == id_or_slug:
                found = True
                logger.info(f"Deleted config: {c['id']}")
            else:
                new_configs.append(c)

        if not found:
            raise ConfigNotFoundError(f"Config not found: {id_or_slug}")

        data["configs"] = new_configs
        self._write_data(data)
        self._invalidate_cache()

    @_locked
    def update_ring_status(
        self,
        id_or_slug: str,
        status: str,
        timestamp: Optional[datetime] = None,
    ) -> None:
        """Update last ring status for a configuration."""
        data = self._read_data_for_update()
        configs = data.get("configs", [])

        target_id = None
        try:
            target_id = UUID(id_or_slug)
        except ValueError:
            pass

        for c in configs:
            c_id = UUID(c['id']) if isinstance(c['id'], str) else c['id']
            if (target_id and c_id == target_id) or c.get('slug') == id_or_slug:
                c['last_ring_at'] = (timestamp or datetime.now(timezone.utc)).isoformat()
                c['last_ring_status'] = status
                break

        data["configs"] = configs
        self._write_data(data)
        self._invalidate_cache()


class EventStorage:
    """JSONL file storage for ring events."""

    def __init__(self, file_path: Optional[str] = None):
        self.file_path = file_path or get_settings().events_file
        self._last_pruned_at: Optional[datetime] = None

    @_locked
    def _append(self, line: str) -> None:
        with open(self.file_path, "a") as f:
            f.write(line)

    def append_event(self, event: RingEvent) -> None:
        """Append a single event to the JSONL file."""
        self._append(event.model_dump_json() + "\n")
        self._maybe_prune()

    @_locked
    def prune_events(self) -> int:
        """Remove events older than retention period. Returns number of pruned events."""
        retention_days = get_settings().event_retention_days
        if retention_days == 0:
            logger.debug("Event retention disabled (0), skipping prune")
            return 0

        if not os.path.exists(self.file_path):
            return 0

        cutoff = datetime.now(timezone.utc) - timedelta(days=retention_days)
        kept_lines: list[str] = []
        total = 0

        with open(self.file_path, "r") as f:
            for line in f:
                stripped = line.strip()
                if not stripped:
                    continue
                total += 1
                try:
                    data = json.loads(stripped)
                    ts = datetime.fromisoformat(data["timestamp"])
                    if ts >= cutoff:
                        kept_lines.append(stripped + "\n")
                except Exception:
                    kept_lines.append(stripped + "\n")

        pruned = total - len(kept_lines)
        if pruned == 0:
            self._last_pruned_at = datetime.now(timezone.utc)
            return 0

        replace_file(self.file_path, "".join(kept_lines))

        self._last_pruned_at = datetime.now(timezone.utc)
        logger.info(f"Pruned {pruned} events older than {retention_days} days ({len(kept_lines)} kept)")
        return pruned

    def _maybe_prune(self) -> None:
        """Prune if last prune was more than 24 hours ago."""
        now = datetime.now(timezone.utc)
        if self._last_pruned_at is not None and (now - self._last_pruned_at) < timedelta(hours=24):
            return
        try:
            self.prune_events()
        except Exception:
            logger.exception("Failed to prune events")

    def list_events(
        self,
        config_id: Optional[UUID] = None,
        since: Optional[datetime] = None,
        until: Optional[datetime] = None,
        result: Optional[str] = None,
        trigger_type: Optional[str] = None,
        limit: int = 50,
        offset: int = 0,
    ) -> tuple[list[RingEvent], int]:
        """Read events, filter, sort newest-first, paginate. Returns (events, total)."""
        if not os.path.exists(self.file_path):
            return [], 0

        events: list[RingEvent] = []
        with exclusive_lock(self.file_path), open(self.file_path) as f:
            lines = f.readlines()
        for line in lines:
            line = line.strip()
            if not line:
                continue
            try:
                events.append(RingEvent.model_validate_json(line))
            except Exception:
                logger.warning("Skipping malformed event line")

        # Filter
        if config_id is not None:
            events = [e for e in events if e.config_id == config_id]
        if since is not None:
            events = [e for e in events if e.timestamp >= since]
        if until is not None:
            events = [e for e in events if e.timestamp <= until]
        if result is not None:
            events = [e for e in events if e.result == result]
        if trigger_type is not None:
            events = [e for e in events if e.trigger_type == trigger_type]

        # Sort newest first
        events.sort(key=lambda e: e.timestamp, reverse=True)

        total = len(events)
        events = events[offset:offset + limit]
        return events, total


# Global storage instances
_storage: Optional[ConfigStorage] = None
_event_storage: Optional[EventStorage] = None


def get_storage() -> ConfigStorage:
    """Get storage instance."""
    global _storage
    if _storage is None:
        _storage = ConfigStorage()
    return _storage


def get_event_storage() -> EventStorage:
    """Get event storage instance."""
    global _event_storage
    if _event_storage is None:
        _event_storage = EventStorage()
    return _event_storage
