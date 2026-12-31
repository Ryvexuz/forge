"""Writes what was learned into one file for our own programs: all weights in the order in which the parts of
the net stand in `Net::from_numbers` of `platform/mediaio/src/clean_net.rs`, as numbers of two bytes.

    pack.py OUT/last.pt clean_net.bin
"""
import sys

import numpy as np
import torch

import net as ours


def main():
    calm = torch.load(sys.argv[1], map_location="cpu", weights_only=True)["calm"]
    model = ours.Net()
    model.load_state_dict(calm)
    layers = [model.begin, *model.down, *model.up, *model.after, model.fine, model.last, model.say, *model.coarse]
    with open(sys.argv[2], "wb") as file:
        for layer in layers:
            for part in (layer.weight, layer.bias):
                # A square kernel row by row, for each output and input.
                file.write(part.detach().numpy().astype("<f2").tobytes())


main()
