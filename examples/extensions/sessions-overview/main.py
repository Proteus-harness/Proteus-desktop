#!/usr/bin/env python3
"""Example extension for proteus-native: reads the agent server itself and
answers with widget trees. Protocol: one JSON object per line on stdio."""

from collections import defaultdict
import json
import sys
import urllib.request

# The agent server is local; system proxies must not intercept it.
DIRECT = urllib.request.build_opener(urllib.request.ProxyHandler({}))

server = {}
clicks = 0


def send(message):
    sys.stdout.write(json.dumps(message, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def api(path):
    request = urllib.request.Request(
        server["origin"] + path,
        headers={"Authorization": "Bearer " + server["token"]},
    )
    with DIRECT.open(request, timeout=10) as response:
        return json.load(response)


def panel():
    try:
        sessions = api("/sessions")
    except Exception as error:  # noqa: BLE001 - shown to the user
        return {"type": "text", "text": f"Сервер недоступен: {error}", "tone": "danger"}
    rows = [
        [s.get("preview") or "Новая сессия", str(s.get("message_count", 0))]
        for s in sessions[:20]
    ]
    return {
        "type": "stack",
        "gap": "medium",
        "children": [
            {
                "type": "stack",
                "direction": "row",
                "children": [
                    {"type": "metric", "label": "Сессий", "value": str(len(sessions))},
                    {"type": "metric", "label": "Нажатий", "value": str(clicks), "tone": "accent"},
                ],
            },
            {"type": "card", "title": "Последние", "children": [
                {"type": "table", "columns": ["Сессия", "Сообщений"], "rows": rows},
            ]},
            {"type": "stack", "direction": "row", "children": [
                {"type": "button", "label": "Нажать", "action": "click", "variant": "primary"},
                {"type": "button", "label": "Открыть документ", "action": "open"},
            ]},
        ],
    }


def document(argument):
    return {"type": "card", "title": f"Документ «{argument}»", "children": [
        {"type": "text", "text": "Документы открываются вкладками с аргументом."},
        {"type": "bar_chart", "bars": [
            {"label": "нажатия", "value": clicks},
            {"label": "пример", "value": 3, "tone": "success"},
        ]},
    ]}


def badge():
    return {"type": "badge", "label": str(clicks), "tone": "accent"}


NO_CONTEXT = object()


class View:
    __slots__ = ("surface", "argument", "sequence", "context", "session")

    def __init__(self):
        self.surface = None
        self.argument = None
        self.sequence = 0
        self.context = NO_CONTEXT
        self.session = None


views = {}
# Rehost or action can arrive before render. Do not add those records to
# the mounted order until the first render.
pending_views = defaultdict(View)
contexts = {}


def view_state(view):
    state = views.get(view)
    return pending_views[view] if state is None else state


def render(view, state):
    if state.surface == "panel":
        root = panel()
    elif state.surface == "badge":
        root = badge()
    else:
        root = document(state.argument)
    send({"type": "view", "session_dir": state.session, "view": view,
          "root": root, "sequence": state.sequence})


for line in sys.stdin:
    message = json.loads(line)
    kind = message["type"]
    if kind == "hello":
        server = message["server"]
    elif kind == "context":
        contexts[message["context"]] = message.get("session_dir")
    elif kind == "close_context":
        contexts.pop(message["context"], None)
    elif kind == "rehost":
        context, view = message["context"], message["view"]
        state = view_state(view)
        state.context = context
        state.session = contexts.get(context)
    elif kind == "render":
        context, view = message["context"], message["view"]
        state = view_state(view)
        state.context = context
        state.session = message.get("session_dir")
        state.surface = message["surface"]
        state.argument = message.get("argument")
        pending_views.pop(view, None)
        views[view] = state
        render(view, state)
    elif kind == "close":
        view = message["view"]
        if views.pop(view, None) is None:
            pending_views.pop(view, None)
    elif kind == "action":
        sequence, view = message["sequence"], message["view"]
        state = view_state(view)
        state.sequence = sequence
        if message["action"] == "click":
            clicks += 1
        elif message["action"] == "open":
            if state.context is NO_CONTEXT:
                raise KeyError(view)
            send({"type": "open_document", "context": state.context,
                  "view": view, "argument": f"клик-{clicks}"})
        for mounted, state in views.items():
            render(mounted, state)
    elif kind == "event":
        context = message["context"]
        session = message.get("session_dir")
        contexts[context] = session
        for view, state in views.items():
            if state.context == context:
                state.session = session
                render(view, state)
