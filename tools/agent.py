#!/usr/bin/env python3
"""GPUI inspector CLI and MCP stdio server. Python 3.10+, standard library only."""

import argparse
from collections import OrderedDict
import json
import math
import sys
import time
import urllib.error
import urllib.request


BASE = "http://127.0.0.1:4249"
MAX_BYTES = 16 * 1024 * 1024
MAX_LINE = 1024 * 1024
MAX_LIMIT = 200
PROTOCOLS = ("2024-11-05", "2025-03-26", "2025-06-18")


class InspectorError(Exception):
    pass


def request(path, method="GET"):
    # Loopback inspection must not traverse a machine's HTTP proxy.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(urllib.request.Request(BASE + path, method=method), timeout=5) as response:
            data = response.read(MAX_BYTES + 1)
            if len(data) > MAX_BYTES:
                raise InspectorError("Inspector response exceeds 16 MiB.")
            return data
    except urllib.error.HTTPError as error:
        try:
            detail = json.loads(error.read(4096)).get("error")
        except (ValueError, AttributeError):
            detail = None
        error.close()
        if error.code == 404:
            raise InspectorError("Loaded DLL lacks the agent API. Eject and inject the current build.") from None
        raise InspectorError(detail if isinstance(detail, str) else f"Inspector returned HTTP {error.code}.") from None
    except (OSError, urllib.error.URLError) as error:
        raise InspectorError("Cannot reach 127.0.0.1:4249. Start Desktop Phoenix and run inject.exe.") from error


def fetch_snapshot(refresh):
    if refresh:
        request("/rescan", "POST")
        time.sleep(0.65)
    try:
        data = json.loads(request("/api/v1/snapshot"))
    except (ValueError, UnicodeError) as error:
        raise InspectorError("Inspector returned invalid JSON.") from error
    if not isinstance(data, dict) or data.get("api_version") != 1 or not isinstance(data.get("windows"), list):
        raise InspectorError("Unsupported inspector API; update the DLL and agent.py together.")
    return data


def contains(node, x, y):
    b = node["bounds"]
    return b["x"] <= x < b["x"] + b["w"] and b["y"] <= y < b["y"] + b["h"]


def area(node):
    return node["bounds"]["w"] * node["bounds"]["h"]


class Snapshot:
    def __init__(self, key, data):
        self.key = key
        self.data = data
        self.created = time.monotonic()
        self.nodes = {}
        self.windows = {}
        for window in data["windows"]:
            wid = window["id"]
            roots = []
            self.windows[wid] = {k: v for k, v in window.items() if k != "roots"}
            self.windows[wid]["roots"] = roots
            stack = [(node, f"{wid}/{i}", None, 0) for i, node in reversed(list(enumerate(window["roots"])))]
            while stack:
                raw, ref, parent, depth = stack.pop()
                children = [f"{ref}/{i}" for i in range(len(raw["children"]))]
                self.nodes[ref] = {
                    "ref": ref, "window": wid, "parent": parent, "depth": depth,
                    "kind": "div" if raw.get("element") is not None else "view",
                    "entity_id": raw["entity_id"], "name": raw["name"],
                    "element": raw.get("element"), "bounds": raw["bounds"], "children": children,
                }
                if parent is None:
                    roots.append(ref)
                stack.extend((child, children[i], ref, depth + 1)
                             for i, child in reversed(list(enumerate(raw["children"]))))

    def summary(self):
        windows = []
        for wid, window in self.windows.items():
            windows.append({**window, "node_count": sum(n["window"] == wid for n in self.nodes.values())})
        return {
            **self.meta(), "api_version": 1,
            "coordinate_space": self.data["coordinate_space"],
            "hit_test": self.data["hit_test"], "unavailable": self.data["unavailable"],
            "windows": windows,
            "ready": bool(self.nodes),
            "note": "Cached observed layout, not a visibility or clickability guarantee. "
                    "Keep Discord visible; capture again after UI changes. Closed windows may remain cached.",
        }

    def meta(self):
        return {"snapshot": self.key, "snapshot_age_ms": int((time.monotonic() - self.created) * 1000)}

    def node(self, ref):
        if ref not in self.nodes:
            raise InspectorError("Unknown node ref in this snapshot; use tree or find first.")
        return self.nodes[ref]

    def window(self, wid):
        if wid not in self.windows:
            raise InspectorError("Unknown window; use snapshot to list window IDs.")
        return self.windows[wid]

    def ancestors(self, node):
        chain = []
        while node["parent"] is not None:
            node = self.node(node["parent"])
            chain.append(self.brief(node))
        return list(reversed(chain))

    @staticmethod
    def brief(node):
        return {**{k: v for k, v in node.items() if k != "children"}, "child_count": len(node["children"])}

    def query(self, operation, args):
        if operation == "inspect":
            node = self.node(args["ref"])
            return {**self.meta(), "node": self.brief(node), "ancestors": self.ancestors(node),
                    "children": self.page([self.brief(self.node(ref)) for ref in node["children"]], args)}
        if operation == "hit_test":
            return self.hit(args["window"], args["x"], args["y"])
        wid = args.get("window")
        if wid is not None:
            self.window(wid)
        nodes = [node for node in self.nodes.values() if wid is None or node["window"] == wid]
        if operation == "find":
            if not any(args.get(k) for k in ("name", "element", "entity_id")):
                raise InspectorError("Provide name, element, or entity_id to find.")
            nodes = [n for n in nodes if all(
                not args.get(k) or (str(n.get(k) or "") == args[k] if k == "entity_id"
                                    else args[k].casefold() in (n.get(k) or "").casefold())
                for k in ("name", "element", "entity_id"))]
        elif operation == "tree":
            if args.get("root"):
                root = self.node(args["root"])
                nodes = [n for n in nodes if n["ref"] == root["ref"] or n["ref"].startswith(root["ref"] + "/")]
                base_depth = root["depth"]
            else:
                base_depth = 0
            nodes = [n for n in nodes if n["depth"] - base_depth <= args.get("depth", 4)]
        return {**self.meta(), **self.page([self.brief(n) for n in nodes], args)}

    @staticmethod
    def page(items, args):
        offset, limit = args.get("offset", 0), args.get("limit", 50)
        end = offset + limit
        return {"items": items[offset:end], "total": len(items),
                "next_offset": end if end < len(items) else None}

    def hit(self, wid, x, y):
        roots = [self.node(ref) for ref in self.window(wid)["roots"]]
        largest = max((area(n) for n in roots), default=0)
        root = next((n for n in reversed(roots) if contains(n, x, y)
                     and not (not n["children"] and area(n) >= largest)), None)
        best = []
        if root:
            # Match tree::chain: deepest, then smallest leaf, then last painted.
            stack = [(root, [root])]
            while stack:
                node, chain = stack.pop()
                if (len(chain), -area(node)) >= (len(best), -area(best[-1]) if best else -math.inf):
                    best = chain
                stack.extend((self.node(ref), chain + [self.node(ref)])
                             for ref in reversed(node["children"]) if contains(self.node(ref), x, y))
        return {**self.meta(), "window": wid, "point": {"x": x, "y": y},
                "coordinate_space": self.data["coordinate_space"], "heuristic": True,
                "chain": [self.brief(n) for n in best],
                "target": self.brief(best[-1]) if best else None}


STRING = {"type": "string", "minLength": 1}
PAGE = {"offset": {"type": "integer", "minimum": 0},
        "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIMIT}}
COMMON = {"snapshot": STRING, "window": STRING}


def tool(name, description, properties, required, read_only=True):
    return {"name": "gpui_" + name, "description": description,
            "inputSchema": {"type": "object", "properties": properties,
                            "required": required, "additionalProperties": False},
            "annotations": {"readOnlyHint": read_only, "openWorldHint": False,
                            **({"destructiveHint": False, "idempotentHint": True} if not read_only else {})}}


TOOLS = [
    tool("accessibility", "Enable or disable the native Accessibility panel in Phoenix DevTools. "
         "Omit enabled to read status. This changes only the panel's menu gate in memory, "
         "and restores it on inspector unload. Reopen DevTools' overflow menu afterwards.",
         {"enabled": {"type": "boolean"}}, [], read_only=False),
    tool("snapshot", "Capture observed Discord layout and list windows. Call first, then reuse snapshot "
         "for queries. refresh requests a redraw (default true); Discord must be visible. "
         "Only the last four snapshots are retained; old refs must not be used with a new snapshot.",
         {"refresh": {"type": "boolean"}}, []),
    tool("tree", "List a bounded tree in paint order, with parent refs. Depth is relative to root "
         "(default 4). Follow next_offset for more. Bounds use window client logical pixels.",
         {**COMMON, **PAGE, "root": STRING, "depth": {"type": "integer", "minimum": 0, "maximum": 100}},
         ["snapshot"]),
    tool("find", "Find view type or element ID by case-insensitive substring, or exact decimal entity_id. "
         "Multiple filters are ANDed. Does not search chat text.",
         {**COMMON, **PAGE, "name": STRING, "element": STRING, "entity_id": STRING}, ["snapshot"]),
    tool("inspect", "Read a node, its root-to-parent ancestry, and paginated direct children.",
         {"snapshot": STRING, "ref": STRING, **PAGE}, ["snapshot", "ref"]),
    tool("hit_test", "Find the likely element at window-client logical x,y without moving the mouse. "
         "Returns root-to-target chain. Bounds heuristic, not GPUI input dispatch or proof of clickability. "
         "Screen/screenshot coordinates are not accepted.",
         {**COMMON, "x": {"type": "number"}, "y": {"type": "number"}}, ["snapshot", "window", "x", "y"]),
]


def validate(schema, args):
    if not isinstance(args, dict):
        raise InspectorError("arguments must be an object")
    if set(args) - schema["properties"].keys():
        raise InspectorError("Unknown argument")
    if any(key not in args for key in schema["required"]):
        raise InspectorError("Missing required argument")
    for key, value in args.items():
        spec = schema["properties"][key]
        valid = {"string": isinstance(value, str) and bool(value),
                 "boolean": type(value) is bool, "integer": type(value) is int,
                 "number": type(value) is int or type(value) is float and math.isfinite(value)}[spec["type"]]
        if not valid or ("minimum" in spec and value < spec["minimum"]) or ("maximum" in spec and value > spec["maximum"]):
            raise InspectorError(f"Invalid {key}")


class Agent:
    def __init__(self, fetch=fetch_snapshot):
        self.fetch = fetch
        self.snapshots = OrderedDict()
        self.sequence = 0

    def call(self, name, args):
        spec = next((t for t in TOOLS if t["name"] == name), None)
        if spec is None:
            raise InspectorError("Unknown tool")
        validate(spec["inputSchema"], args)
        if name == "gpui_accessibility":
            path, method = "/api/v1/accessibility", "GET"
            if "enabled" in args:
                path += "/enable" if args["enabled"] else "/disable"
                method = "POST"
            return json.loads(request(path, method))
        if name == "gpui_snapshot":
            data = self.fetch(args.get("refresh", True))
            self.sequence += 1
            key = f"s{self.sequence}"
            snapshot = Snapshot(key, data)
            self.snapshots[key] = snapshot
            if len(self.snapshots) > 4:
                self.snapshots.popitem(last=False)
            return snapshot.summary()
        snapshot = self.snapshots.get(args["snapshot"])
        if snapshot is None:
            raise InspectorError("Unknown or expired snapshot. Call gpui_snapshot, then query its refs.")
        return snapshot.query(name.removeprefix("gpui_"), args)


def rpc(agent, message):
    if not isinstance(message, dict) or message.get("jsonrpc") != "2.0" or not isinstance(message.get("method"), str):
        return {"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "Invalid Request"}}
    if "id" not in message:
        return None
    if type(message["id"]) not in (str, int):
        return {"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "Invalid request ID"}}
    response = {"jsonrpc": "2.0", "id": message["id"]}
    method, params = message["method"], message.get("params", {})
    if not isinstance(params, dict):
        return {**response, "error": {"code": -32602, "message": "params must be an object"}}
    if method == "initialize":
        requested = params.get("protocolVersion")
        result = {"protocolVersion": requested if requested in PROTOCOLS else PROTOCOLS[-1],
                  "capabilities": {"tools": {}},
                  "serverInfo": {"name": "gpui-inspector", "version": "0.1.0"},
                  "instructions": "Call gpui_snapshot first. Reuse its snapshot ID for queries; capture "
                  "again after UI changes. gpui_accessibility controls native panel visibility. "
                  "Text, style, state and input are unavailable."}
    elif method == "ping":
        result = {}
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        try:
            value = agent.call(params.get("name"), params.get("arguments", {}))
            result = {"content": [{"type": "text", "text": json.dumps(value, ensure_ascii=False)}],
                      "structuredContent": value, "isError": False}
        except InspectorError as error:
            result = {"content": [{"type": "text", "text": str(error)}], "isError": True}
    else:
        return {**response, "error": {"code": -32601, "message": "Method not found"}}
    return {**response, "result": result}


def serve(inp, out):
    agent = Agent()
    while line := inp.readline(MAX_LINE + 1):
        if len(line) > MAX_LINE:
            # Do not treat the rest of an oversized message as more requests.
            while line and not line.endswith("\n"):
                line = inp.readline(MAX_LINE + 1)
            response = {"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "Request too large"}}
        else:
            try:
                response = rpc(agent, json.loads(line))
            except (ValueError, RecursionError):
                response = {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "Parse error"}}
        if response is not None:
            out.write(json.dumps(response, ensure_ascii=False, allow_nan=False) + "\n")
            out.flush()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("mcp", help="Serve MCP JSON-RPC over stdio")
    sub.add_parser("status", help="List observed windows and capabilities without refreshing")
    native = sub.add_parser("accessibility", help="Control the native Accessibility panel's menu visibility")
    native.add_argument("action", choices=("status", "enable", "disable"))
    for name in ("tree", "find", "inspect", "hit-test"):
        command = sub.add_parser(name)
        command.add_argument("--no-refresh", action="store_true", help="Use the cached layout")
        command.add_argument("--window", required=name == "hit-test")
        if name != "hit-test":
            command.add_argument("--limit", type=int, default=50)
            command.add_argument("--offset", type=int, default=0)
        if name == "tree":
            command.add_argument("--root")
            command.add_argument("--depth", type=int, default=4)
        elif name == "find":
            for field in ("name", "element", "entity-id"):
                command.add_argument("--" + field)
        elif name == "inspect":
            command.add_argument("--entity-id", required=True, help="Exact view entity ID; use MCP to inspect div refs")
        else:
            command.add_argument("x", type=float)
            command.add_argument("y", type=float)
    args = vars(parser.parse_args())
    command = args.pop("command")
    if command == "mcp":
        serve(sys.stdin, sys.stdout)
        return 0
    try:
        agent = Agent()
        if command == "accessibility":
            action = args["action"]
            result = agent.call("gpui_accessibility", {} if action == "status" else {"enabled": action == "enable"})
            print(json.dumps(result, ensure_ascii=False))
            return 0
        refresh = not args.pop("no_refresh", False) and command != "status"
        summary = agent.call("gpui_snapshot", {"refresh": refresh})
        if command == "status":
            result = summary
        else:
            if command == "inspect":
                matches = agent.call("gpui_find", {"snapshot": summary["snapshot"],
                                     "entity_id": args.pop("entity_id"),
                                     **({"window": args["window"]} if args["window"] else {})})
                args.pop("window")
                if matches["total"] != 1:
                    raise InspectorError("Entity did not match exactly one node; use MCP to inspect snapshot refs.")
                args["ref"] = matches["items"][0]["ref"]
            result = agent.call("gpui_" + command.replace("-", "_"),
                                {"snapshot": summary["snapshot"], **{k: v for k, v in args.items() if v is not None}})
            result["capture"] = summary
        print(json.dumps(result, ensure_ascii=False, allow_nan=False))
        return 0
    except InspectorError as error:
        print(json.dumps({"error": str(error)}))
        return 1


if __name__ == "__main__":
    for stream in (sys.stdin, sys.stdout):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(encoding="utf-8")
    sys.exit(main())
