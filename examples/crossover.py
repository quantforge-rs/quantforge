"""A moving-average crossover, the strategy of the README's quickstart: long
while the fast average of closes is above the slow one, and flat while it is
below."""

from collections import deque

import quantforge_py as qf


class Crossover(qf.Strategy):
    def __init__(self, fast, slow):
        if not 0 < fast < slow:
            raise ValueError("fast must be at least 1 and smaller than slow")
        self.fast, self.slow = fast, slow
        # The closes of the last `slow` bars, the newest last.
        self.closes = deque(maxlen=slow)

    def on_bar(self, ctx, bar):
        self.closes.append(bar.close)
        if len(self.closes) < self.slow:
            return None  # still warming up
        closes = list(self.closes)
        fast = sum(closes[-self.fast :]) / self.fast
        slow = sum(closes) / self.slow
        if fast > slow:
            return qf.TargetPosition.LONG_ALL_IN
        if fast < slow:
            return qf.TargetPosition.FLAT
        return None  # equal: keep the position held
