from __future__ import annotations

from enum import Enum
from typing import Any


class ErrorCode(str, Enum):
    INVALID = "invalid"
    UNAUTHORIZED = "unauthorized"
    PERMISSION_DENIED = "permission_denied"
    NOT_FOUND = "not_found"
    CONFLICT = "conflict"
    PAYLOAD_TOO_LARGE = "payload_too_large"
    LIMIT_EXCEEDED = "limit_exceeded"
    BUDGET_EXCEEDED = "budget_exceeded"
    UNAVAILABLE = "unavailable"
    INTERNAL = "internal"
    UNKNOWN = "unknown"

    @classmethod
    def parse(cls, value: Any) -> ErrorCode:
        if isinstance(value, str):
            try:
                return cls(value)
            except ValueError:
                return cls.UNKNOWN
        return cls.UNKNOWN


class UnavailableReason(str, Enum):
    TIMEOUT = "timeout"
    UNREACHABLE = "unreachable"
    NOT_READY = "not_ready"
    INVALID_RESPONSE = "invalid_response"


class KeepError(Exception):
    def __init__(
        self,
        message: str,
        *,
        status: int | None = None,
        code: ErrorCode | None = None,
        reason: str | None = None,
        details: Any = None,
        unavailable_reason: UnavailableReason | None = None,
    ) -> None:
        super().__init__(message)
        self.status = status
        self.code = code
        self.reason = reason
        self.details = details
        self.unavailable_reason = unavailable_reason

    @property
    def is_retryable(self) -> bool:
        return self.code == ErrorCode.UNAVAILABLE or self.unavailable_reason is not None

    @classmethod
    def api(
        cls,
        *,
        status: int,
        code: ErrorCode,
        message: str,
        reason: str | None = None,
        details: Any = None,
    ) -> KeepError:
        return cls(
            f"keep api error ({code.value}): {message}",
            status=status,
            code=code,
            reason=reason,
            details=details,
        )

    @classmethod
    def unavailable(
        cls,
        reason: UnavailableReason,
        message: str,
        *,
        status: int | None = None,
    ) -> KeepError:
        return cls(
            f"keep unavailable ({reason.value}): {message}",
            status=status,
            unavailable_reason=reason,
        )
