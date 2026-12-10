"""Read the results array from an OSV scanner report."""

import json


def read_results(report):
    data = json.load(report)
    if not isinstance(data, dict) or not isinstance(data.get("results"), list):
        raise ValueError("OSV report requires a results array")
    return data["results"]
