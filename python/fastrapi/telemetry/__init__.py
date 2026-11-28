from ._types import TelemetryConfig as TelemetryConfig
from ._types import TelemetryData as TelemetryData

try:
    from ._api import get_telemetry_data as get_telemetry_data
except ModuleNotFoundError as exc:
    # opentelemetry is an optional extra of fastrapi, so the public names stay importable without it.
    if not (exc.name or "").startswith("opentelemetry"):
        raise

    def get_telemetry_data(context: object = None) -> TelemetryData | None:
        """Read local FastAPI data from an OpenTelemetry context.

        Without OpenTelemetry there is no request context, so this returns `None`.
        """
        return None
