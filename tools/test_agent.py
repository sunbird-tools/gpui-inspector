import copy
import io
import json
from pathlib import Path
import subprocess
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import patch

import agent


def node(name, x=0, y=0, w=100, h=100, children=(), element=None, entity="1"):
    return {"entity_id": entity if element is None else None, "name": name,
            "element": element, "bounds": dict(x=x, y=y, w=w, h=h), "children": list(children)}


def fixture():
    button = node("demo::Button", 60, 10, 10, 10,
                  [node(None, 61, 11, 5, 5, element="send-icon")], entity="18446744073709551615")
    root = node("demo::Root", children=[
        node("demo::Left", w=50), node("demo::Right", x=50, w=50, children=[button]),
        node("demo::Layer")])
    return {"api_version": 1, "coordinate_space": "window_client_logical_pixels",
            "hit_test": "bounds_heuristic_not_input_dispatch", "unavailable": ["text", "style", "view_state", "screen_coordinates"],
            "windows": [{"id": "w1", "tree_age_ms": 10, "activity_age_ms": 2,
                         "roots": [root, node("demo::Popover", y=50, w=20, h=20), node("demo::EmptyLayer")]},
                        {"id": "w2", "tree_age_ms": None, "activity_age_ms": 1, "roots": []}]}


class QueryTests(unittest.TestCase):
    def setUp(self):
        self.source = fixture()
        self.agent = agent.Agent(lambda refresh: copy.deepcopy(self.source))
        self.summary = self.agent.call("gpui_snapshot", {})

    def call(self, operation, **args):
        return self.agent.call("gpui_" + operation, {"snapshot": "s1", **args})

    def test_capture_and_precise_ids(self):
        self.assertTrue(self.summary["ready"])
        self.assertEqual(self.summary["windows"][0]["node_count"], 8)
        found = self.call("find", entity_id="18446744073709551615")
        self.assertEqual(found["items"][0]["name"], "demo::Button")
        self.assertEqual(self.call("find", element="SEND-icon")["total"], 1)
        self.assertEqual(self.call("find", name="button", element="send")["total"], 0)

    def test_pagination_and_relative_depth(self):
        first = self.call("tree", limit=2)
        second = self.call("tree", limit=2, offset=first["next_offset"])
        self.assertEqual(len(first["items"]), 2)
        self.assertNotEqual(first["items"][0]["ref"], second["items"][0]["ref"])
        limited = self.call("tree", root="w1/0/1", depth=1)
        self.assertEqual([n["name"] for n in limited["items"]], ["demo::Right", "demo::Button"])
        self.assertEqual(self.call("tree", window="w2")["total"], 0)

    def test_ancestry_and_div_identity(self):
        ref = self.call("find", element="send-icon")["items"][0]["ref"]
        result = self.call("inspect", ref=ref)
        self.assertEqual([n["name"] for n in result["ancestors"]], ["demo::Root", "demo::Right", "demo::Button"])
        self.assertIsNone(result["node"]["entity_id"])
        self.assertEqual(result["node"]["kind"], "div")

    def test_hit_matches_native_chain_rules(self):
        def names(x, y):
            return [n["element"] or n["name"] for n in self.call("hit_test", window="w1", x=x, y=y)["chain"]]
        self.assertEqual(names(62, 12), ["demo::Root", "demo::Right", "demo::Button", "send-icon"])
        self.assertEqual(names(10, 10), ["demo::Root", "demo::Left"])
        self.assertEqual(names(10, 60), ["demo::Popover"])
        self.assertEqual(names(200, 0), [])
        self.assertEqual(names(100, 0), [])
        self.assertEqual(self.call("hit_test", window="w2", x=0, y=0)["chain"], [])
        self.assertIsNone(self.call("hit_test", window="w1", x=10**400, y=0)["target"])

    def test_equal_hits_choose_last_painted(self):
        self.source["windows"][0]["roots"][0]["children"].append(node("demo::Last", w=50))
        self.agent.call("gpui_snapshot", {})
        result = self.agent.call("gpui_hit_test", {"snapshot": "s2", "window": "w1", "x": 1, "y": 1})
        self.assertEqual(result["target"]["name"], "demo::Last")

    def test_snapshots_are_immutable_and_expire(self):
        self.source["windows"] = []
        self.agent.call("gpui_snapshot", {})
        self.assertGreater(self.call("tree")["total"], 0)
        for _ in range(3):
            self.agent.call("gpui_snapshot", {})
        with self.assertRaisesRegex(agent.InspectorError, "expired"):
            self.call("tree")

    def test_invalid_queries_are_explicit(self):
        for name, args in [("tree", {"limit": 201}), ("tree", {"offset": -1}),
                           ("tree", {"depth": True}), ("tree", {"unexpected": 1}),
                           ("tree", {"window": "bad"}), ("find", {}),
                           ("inspect", {"ref": "w1/999"}),
                           ("hit_test", {"window": "w1", "x": float("nan"), "y": 0})]:
            with self.subTest(name=name, args=args), self.assertRaises(agent.InspectorError):
                self.call(name, **args)


class ProtocolTests(unittest.TestCase):
    def test_cli_find_and_inspect_emit_json(self):
        for arguments in (["find", "--element", "icon"],
                          ["inspect", "--entity-id", "18446744073709551615"]):
            server = agent.Agent(lambda refresh: fixture())
            output = io.StringIO()
            with patch.object(agent, "Agent", return_value=server), patch.object(sys, "argv", ["agent.py", *arguments]), patch.object(sys, "stdout", output):
                code = agent.main()
            self.assertEqual(code, 0)
            result = json.loads(output.getvalue())
            self.assertTrue(result["capture"]["ready"])
            if arguments[0] == "inspect":
                self.assertEqual(result["node"]["name"], "demo::Button")
                self.assertEqual(len(result["ancestors"]), 2)
            else:
                self.assertEqual(result["total"], 1)

    def test_stdio_handshake_and_discovery_without_discord(self):
        messages = [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            {"jsonrpc": "2.0", "id": 3, "method": "ping"},
        ]
        run = subprocess.run([sys.executable, str(Path(agent.__file__)), "mcp"],
                             input="\n".join(map(json.dumps, messages)) + "\n",
                             capture_output=True, text=True, timeout=5)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(run.stderr, "")
        replies = [json.loads(line) for line in run.stdout.splitlines()]
        self.assertEqual([r["id"] for r in replies], [1, 2, 3])
        self.assertEqual(replies[0]["result"]["protocolVersion"], "2024-11-05")
        self.assertEqual(len(replies[1]["result"]["tools"]), 6)

    def test_accessibility_requires_explicit_boolean_to_change_state(self):
        server = agent.Agent(lambda refresh: self.fail("visibility must not capture a snapshot"))
        with patch.object(agent, "request", return_value=b'{"menu_enabled":true}') as request:
            server.call("gpui_accessibility", {})
            request.assert_called_with("/api/v1/accessibility", "GET")
            server.call("gpui_accessibility", {"enabled": True})
            request.assert_called_with("/api/v1/accessibility/enable", "POST")
            server.call("gpui_accessibility", {"enabled": False})
            request.assert_called_with("/api/v1/accessibility/disable", "POST")
            with self.assertRaises(agent.InspectorError):
                server.call("gpui_accessibility", {"enabled": "false"})
        spec = next(t for t in agent.TOOLS if t["name"] == "gpui_accessibility")
        self.assertFalse(spec["annotations"]["readOnlyHint"])

    def test_tool_calls_and_errors(self):
        server = agent.Agent(lambda refresh: fixture())
        def call(name, args):
            return agent.rpc(server, {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                      "params": {"name": name, "arguments": args}})["result"]
        self.assertFalse(call("gpui_snapshot", {})["isError"])
        result = call("gpui_find", {"snapshot": "s1", "name": "Button"})
        self.assertEqual(result["structuredContent"]["total"], 1)
        self.assertEqual(json.loads(result["content"][0]["text"]), result["structuredContent"])
        self.assertTrue(call("gpui_tree", {"snapshot": "missing"})["isError"])
        self.assertTrue(call("unknown", {})["isError"])
        self.assertEqual(agent.rpc(server, [])["error"]["code"], -32600)
        self.assertEqual(agent.rpc(server, {"jsonrpc": "2.0", "id": {}, "method": "ping"})["error"]["code"], -32600)

    def test_bad_line_does_not_end_session(self):
        output = io.StringIO()
        agent.serve(io.StringIO('garbage\n{"jsonrpc":"2.0","id":1,"method":"ping"}\n'), output)
        replies = list(map(json.loads, output.getvalue().splitlines()))
        self.assertEqual(replies[0]["error"]["code"], -32700)
        self.assertEqual(replies[1]["result"], {})

    def test_http_contract_and_old_dll(self):
        paths = []
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                paths.append((self.path, self.headers["Host"]))
                self.send_response(200 if self.path == "/api/v1/snapshot" else 404)
                self.end_headers()
                self.wfile.write(json.dumps(fixture()).encode())

            def log_message(self, *args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            base = f"http://127.0.0.1:{server.server_port}"
            with patch.object(agent, "BASE", base):
                self.assertEqual(agent.fetch_snapshot(False)["api_version"], 1)
                with self.assertRaisesRegex(agent.InspectorError, "Eject and inject"):
                    agent.request("/old")
            self.assertEqual(paths[0], ("/api/v1/snapshot", base.removeprefix("http://")))
        finally:
            server.shutdown()
            server.server_close()
            thread.join()


if __name__ == "__main__":
    unittest.main()
