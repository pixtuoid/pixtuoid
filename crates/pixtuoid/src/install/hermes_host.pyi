# The part of hermes's plugin API the plugin calls, as hermes-agent v1.1.2
# declares it (hermes_cli/plugins_context.py:73, :703, :1198): hermes publishes no
# types, so the plugin's selftest and hermetic profile back this copy.
from collections.abc import Callable

class PluginContext:
    def register_hook(
        self, hook_name: str, callback: Callable[..., object]
    ) -> object: ...
    def session_cwd(self) -> str: ...
