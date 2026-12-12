"""The strategy the crate's end-to-end tests name in `--strategy`.

It asks for the position on the bars its parameters number, counted from 1 as
it is handed them, and decides nothing on any other: the crate's own test
double (`src/sdk/double.rs`), in Python. Those tests have no interpreter that
holds `quantforge-py`, so a stand-in for one (`worker.rs`, beside this file)
reads the same parameters and drives the double in this class's place. Where
there is an interpreter, this class runs.
"""

import quantforge_py as qf


class OnBars(qf.Strategy):
    name = "on_bars"

    def __init__(self, long=(), flat=(), fails_on=None):
        self.long, self.flat, self.fails_on = long, flat, fails_on
        self.bars = 0

    def on_bar(self, ctx, bar):
        self.bars += 1
        if self.bars == self.fails_on:
            raise ValueError(f"failed on bar {self.bars}")
        if self.bars in self.long:
            return qf.TargetPosition.LONG_ALL_IN
        if self.bars in self.flat:
            return qf.TargetPosition.FLAT
        return None
