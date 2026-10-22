#!/usr/bin/env python3

# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.

"""Closed wire-shape checks, not scene ownership or PDF conformance proof."""

from __future__ import annotations

import copy
import re
import runpy
from pathlib import Path


ROOT = Path(__file__).resolve().parent
SCHEMA_NAME = "document-semantics.pdfua2-2024.v1.json"


def fixture(target: str = "https://example.test/report?a=1#details") -> dict:
    return {
        "schema": "pliego.document-semantics.pdfua2-2024",
        "version": 1,
        "profile": {"schema": "pliego.profile.pdfua2-2024", "version": 1},
        "document": {
            "title": "Synthetic schema fixture",
            "language": "en",
            "nodes": [
                {"id": 0, "parent": None, "role": {"type": "section"},
                 "items": [{"type": "child", "value": 1}]},
                {"id": 1, "parent": 0, "role": {"type": "paragraph"},
                 "items": [{"type": "child", "value": 2}]},
                {"id": 2, "parent": 1, "role": {"type": "link", "target": target},
                 "items": [
                     {"type": "content", "value": {"page_index": 0, "operation_index": 0}},
                     {"type": "annotation", "value": {"page_index": 0, "operation_index": 1}},
                 ]},
            ],
            "artifacts": [],
        },
    }


def main() -> None:
    helpers = runpy.run_path(str(ROOT / "test_contract.py"), run_name="pliego_schema_helpers")
    schema = helpers["load_json"](ROOT / "schema" / SCHEMA_NAME)
    helpers["SCHEMAS"][SCHEMA_NAME] = schema
    helpers["audit_schema"](schema, "", SCHEMA_NAME)
    accepted = rejected = 0

    def check(value: dict, valid: bool, label: str) -> None:
        nonlocal accepted, rejected
        errors = helpers["validate"](value, schema, SCHEMA_NAME)
        if valid:
            errors += helpers["member_order_semantics"](value, schema, SCHEMA_NAME)
        if bool(errors) == valid:
            raise AssertionError(f"{label}: unexpected schema result: {errors}")
        if valid:
            accepted += 1
        else:
            rejected += 1

    for target in [
        "https://example.test/report?a=1#details",
        "http://example.test/",
        "mailto:reader@example.test",
        "https://example.test/%C3%A9?quote=%22&value=%26",
    ]:
        check(fixture(target), True, target)

    linked_figure = fixture()
    linked_figure["document"]["nodes"][2]["items"][0] = {"type": "child", "value": 3}
    linked_figure["document"]["nodes"].append({
        "id": 3, "parent": 2, "role": {"type": "figure", "alt": "Authored linked figure"},
        "items": [{"type": "content", "value": {"page_index": 0, "operation_index": 0}}],
    })
    check(linked_figure, True, "link containing Figure Alt")

    old_paragraph = fixture()
    old_paragraph["document"]["nodes"] = [{
        "id": 0, "parent": None, "role": {"type": "paragraph"},
        "items": [{"type": "content", "value": {"page_index": 0, "operation_index": 0}}],
    }]
    check(old_paragraph, True, "existing paragraph wire shape")

    nested_emphasis = copy.deepcopy(old_paragraph)
    nested_emphasis["document"]["nodes"][0]["items"] = [
        {"type": "content", "value": {"page_index": 0, "operation_index": 0}},
        {"type": "child", "value": 1},
        {"type": "content", "value": {"page_index": 0, "operation_index": 3}},
    ]
    nested_emphasis["document"]["nodes"].extend([
        {"id": 1, "parent": 0, "role": {"type": "strong"},
         "items": [{"type": "content", "value": {"page_index": 0, "operation_index": 1}},
                   {"type": "child", "value": 2}]},
        {"id": 2, "parent": 1, "role": {"type": "emphasis"},
         "items": [{"type": "content", "value": {"page_index": 0, "operation_index": 2}}]},
    ])
    check(nested_emphasis, True, "nested Strong/Emphasis mixed ordered items")
    division = copy.deepcopy(nested_emphasis)
    division["document"]["nodes"][0]["role"] = {"type": "division"}
    check(division, True, "neutral Division mixed ordered text and children")
    empty_division = copy.deepcopy(division)
    empty_division["document"]["nodes"] = [{
        "id": 0, "parent": None, "role": {"type": "division"}, "items": [],
    }]
    check(empty_division, True, "empty neutral grouping has no invented content")
    for role in [{"type": "division", "purpose": "presentation"},
                 {"type": "division", "headers": []},
                 {"type": "Div"}, {"type": "presentation"}]:
        invalid = copy.deepcopy(division)
        invalid["document"]["nodes"][0]["role"] = role
        check(invalid, False, "closed neutral Division wire shape")
    for role in ["strong", "emphasis"]:
        accepted_role = copy.deepcopy(old_paragraph)
        accepted_role["document"]["nodes"][0]["role"] = {"type": role}
        # Wire shape only: native validation rejects this orphan inline role.
        check(accepted_role, True, f"{role} closed wire shape")
        for malformed in [{"type": role, "label": "invented"},
                          {"type": role, "level": 1},
                          {"type": role, "target": "https://example.test/"}]:
            invalid = copy.deepcopy(nested_emphasis)
            invalid["document"]["nodes"][1]["role"] = malformed
            check(invalid, False, f"{role} rejects unknown role fields")
    for malformed in [{"type": "em"}, {"type": "Strong"}, {"type": "strong_emphasis"},
                      {"type": 1}, {}, {"type": "emphasis", "value": {}}]:
        invalid = copy.deepcopy(nested_emphasis)
        invalid["document"]["nodes"][1]["role"] = malformed
        check(invalid, False, "malformed or unimplemented inline role")

    for target in ["", "javascript:alert(1)", "/relative", "https://example.test/café",
                   "https://example.test/a b", "https://example.test/a\n", "https://" + "x" * 8192]:
        check(fixture(target), False, "invalid target shape")

    for role in [{"type": "section", "label": "invented"}, {"type": "link"},
                 {"type": "link", "target": "https://example.test/", "label": "invented"},
                 {"type": "link", "target": 12}, {"type": "unknown"}]:
        invalid = fixture()
        invalid["document"]["nodes"][2]["role"] = role
        check(invalid, False, "closed role")

    for item in [
        {"type": "annotation", "value": 1},
        {"type": "annotation", "value": {"page_index": 0}},
        {"type": "annotation", "value": {"page_index": -1, "operation_index": 1}},
        {"type": "annotation", "value": {"page_index": True, "operation_index": 1}},
        {"type": "annotation", "value": {"page_index": 0, "operation_index": 1, "target": "x"}},
        {"type": "annotation", "value": {"page_index": 0, "operation_index": 1}, "label": "x"},
        {"type": "annotation_ref", "value": {"page_index": 0, "operation_index": 1}},
    ]:
        invalid = fixture()
        invalid["document"]["nodes"][2]["items"][1] = item
        check(invalid, False, "closed annotation reference")

    for location in [[], ["document"], ["document", "nodes", 2]]:
        invalid = copy.deepcopy(fixture())
        parent = invalid
        for part in location:
            parent = parent[part]
        parent["escape_map"] = {}
        check(invalid, False, "closed envelope/document/node")

    # JSON Schema patterns use search, unlike the helper's fullmatch. Preserve
    # the ASCII restriction even for a trailing line terminator under search.
    roles = schema["properties"]["document"]["properties"]["nodes"]["items"]["properties"]["role"]["oneOf"]
    target_schema = next(role for role in roles if role["properties"]["type"]["const"] == "link")["properties"]["target"]
    if re.search(target_schema["pattern"], "https://example.test/\n") is not None:
        raise AssertionError("target pattern must reject terminal LF with JSON Schema search semantics")
    print(f"PASS {accepted} accepted / {rejected} rejected semantic wire shapes; closed schema audited; "
          "not scene ownership, DOM capture, or PDF conformance proof")


if __name__ == "__main__":
    main()
