#!/usr/bin/env python3
"""Control minimo de QEMU por QMP para probar el puntero del menu de Ventoy.

Uso: qmp.py SOCKET ORDEN [ORDEN ...]   (las ordenes se ejecutan en secuencia)

  shot RUTA.png          captura de pantalla (QEMU 7.1 o posterior)
  rel DX DY              movimiento relativo, en pasos pequenos (usb-mouse)
  abs X Y                posicion absoluta 0..32767 (usb-tablet)
  down|up|click BOTON    left o right
  wheel up|down [N]      N muescas de rueda (1 por defecto)
  key TECLA              tecla QEMU (ret, esc, down, up, f1, ...)
  type TEXTO             escribe el texto (teclado US; "\n" no se interpreta)
  sleep SEGUNDOS
  reset                  reinicia la maquina virtual

Ejemplo: qmp.py qmp.sock rel 200 -80 sleep 0.5 shot hover.png click left
"""
import json
import socket
import sys
import time


class Qmp:
    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(path)
        self.file = self.sock.makefile("rwb")
        self._read()  # saludo
        self.cmd("qmp_capabilities")

    def _read(self):
        while True:
            line = self.file.readline()
            if not line:
                raise SystemExit("QMP: conexion cerrada")
            message = json.loads(line)
            if "event" not in message:
                return message

    def cmd(self, name, **arguments):
        request = {"execute": name}
        if arguments:
            request["arguments"] = arguments
        self.file.write(json.dumps(request).encode() + b"\n")
        self.file.flush()
        reply = self._read()
        if "error" in reply:
            raise SystemExit(f"QMP {name}: {reply['error'].get('desc')}")
        return reply.get("return")

    def send(self, *events):
        self.cmd("input-send-event", events=list(events))


def button(qmp, name, down):
    qmp.send({"type": "btn", "data": {"down": down, "button": name}})


# Caracteres de `type` que no son su propio qcode (teclado US).
CHARS = {
    " ": ("spc",), "\n": ("ret",), "-": ("minus",), "_": ("minus", "shift"),
    "=": ("equal",), ".": ("dot",), ",": ("comma",), "/": ("slash",),
    "$": ("4", "shift"), "(": ("9", "shift"), ")": ("0", "shift"),
    ":": ("semicolon", "shift"), ";": ("semicolon",), "\"": ("apostrophe", "shift"),
    "*": ("8", "shift"), "|": ("backslash", "shift"), ">": ("dot", "shift"),
}


def press(qmp, name, modifier=None):
    """Pulsa una tecla QEMU (qcode), con un modificador opcional."""
    keys = [name] if modifier is None else [modifier, name]
    for key in keys:
        qmp.send({"type": "key", "data": {"down": True, "key": {"type": "qcode", "data": key}}})
    time.sleep(0.04)
    for key in reversed(keys):
        qmp.send({"type": "key", "data": {"down": False, "key": {"type": "qcode", "data": key}}})
    time.sleep(0.02)


def run(qmp, args):
    i = 0
    while i < len(args):
        op = args[i]
        i += 1
        if op == "shot":
            qmp.cmd("screendump", filename=args[i], format="png")
            i += 1
        elif op == "rel":
            dx, dy = int(args[i]), int(args[i + 1])
            i += 2
            # Pasos cortos, como una mano real; el raton USB envia +-127 maximo.
            steps = max(1, (max(abs(dx), abs(dy)) + 19) // 20)
            sent_x = sent_y = 0
            for step in range(1, steps + 1):
                x, y = dx * step // steps, dy * step // steps
                qmp.send(
                    {"type": "rel", "data": {"axis": "x", "value": x - sent_x}},
                    {"type": "rel", "data": {"axis": "y", "value": y - sent_y}},
                )
                sent_x, sent_y = x, y
                time.sleep(0.01)
        elif op == "abs":
            qmp.send(
                {"type": "abs", "data": {"axis": "x", "value": int(args[i])}},
                {"type": "abs", "data": {"axis": "y", "value": int(args[i + 1])}},
            )
            i += 2
        elif op in ("down", "up", "click"):
            name = args[i]
            i += 1
            if op in ("down", "click"):
                button(qmp, name, True)
            if op == "click":
                time.sleep(0.08)
            if op in ("up", "click"):
                button(qmp, name, False)
        elif op == "wheel":
            name = "wheel-" + args[i]
            i += 1
            count = 1
            if i < len(args) and args[i].isdigit():
                count = int(args[i])
                i += 1
            for _ in range(count):
                button(qmp, name, True)
                button(qmp, name, False)
                time.sleep(0.05)
        elif op == "key":
            press(qmp, args[i])
            i += 1
        elif op == "type":
            for char in args[i]:
                if char.isupper():
                    press(qmp, char.lower(), "shift")
                else:
                    press(qmp, *CHARS.get(char, (char,)))
            i += 1
        elif op == "sleep":
            time.sleep(float(args[i]))
            i += 1
        elif op == "reset":
            qmp.cmd("system_reset")
        else:
            raise SystemExit(f"Orden desconocida: {op}")


def main():
    if len(sys.argv) < 3:
        raise SystemExit(__doc__)
    run(Qmp(sys.argv[1]), sys.argv[2:])


if __name__ == "__main__":
    main()
