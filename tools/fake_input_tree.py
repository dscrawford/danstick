#!/usr/bin/env python3
"""Fabricate the sysfs, udev and /dev trees of a machine with N gamepads, for timing discovery.

usage: fake_input_tree.py ROOT [--pads 32] [--clones PADS] [--desk 15] [--tritons 0] [--mirrors 0] [--deck]
Writes ROOT/sys, ROOT/run/udev and ROOT/dev; tools/in-fake-tree mounts them over the real ones.
"""
import argparse
import os

KEYBOARD_KEYS = "1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe"
PAD_KEYS = "7fdb000000000000 0 0 0 0"
MOUSE_KEYS = "30000 0 0 0 0"
TRITON_DESCRIPTOR = bytes([0x06, 0x00, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0xC0])


class Tree:
    def __init__(self, root):
        self.root = root
        self.event = 0
        self.hidraw = 0

    def write(self, path, text):
        full = os.path.join(self.root, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "wb") as out:
            out.write(text if isinstance(text, bytes) else text.encode())

    def link(self, path, target):
        full = os.path.join(self.root, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        os.symlink(os.path.relpath(os.path.join(self.root, target), os.path.dirname(full)), full)

    def input(self, parent, name, phys, uniq, vid, pid, caps, props):
        """One input device and its event node; returns the node's number."""
        number = self.event
        self.event += 1
        minor = 64 + number
        device = f"{parent}/input/input{number}"
        self.write(f"{device}/name", name + "\n")
        self.write(f"{device}/phys", phys + "\n")
        self.write(f"{device}/uniq", uniq + "\n")
        self.write(f"{device}/id/bustype", "0003\n")
        self.write(f"{device}/id/vendor", f"{vid:04x}\n")
        self.write(f"{device}/id/product", f"{pid:04x}\n")
        self.write(f"{device}/id/version", "0111\n")
        for leaf in ("ev", "key", "abs", "rel", "msc", "sw", "led", "snd", "ff"):
            self.write(f"{device}/capabilities/{leaf}", caps.get(leaf, "0") + "\n")
        self.write(
            f"{device}/uevent",
            f'PRODUCT=3/{vid:x}/{pid:x}/111\nNAME="{name}"\nPHYS="{phys}"\nUNIQ="{uniq}"\n',
        )
        self.link(f"{device}/subsystem", "sys/class/input")
        self.link(f"sys/class/input/input{number}", device)
        node = f"{device}/event{number}"
        self.write(f"{node}/dev", f"13:{minor}\n")
        self.write(f"{node}/uevent", f"MAJOR=13\nMINOR={minor}\nDEVNAME=input/event{number}\n")
        self.link(f"{node}/subsystem", "sys/class/input")
        self.link(f"{node}/device", device)
        self.link(f"sys/class/input/event{number}", node)
        lines = ["I:1000000", "E:ID_INPUT=1"] + [f"E:{prop}=1" for prop in props]
        self.write(f"run/udev/data/c13:{minor}", "\n".join(lines) + "\n")
        self.write(f"dev/input/event{number}", "")
        return number

    def hid(self, usb, vid, pid, name, uniq, driver, descriptor=b"\x05\x01\x09\x05\xa1\x01\xc0"):
        """One HID device with a hidraw node; returns its sysfs directory."""
        number = self.hidraw
        self.hidraw += 1
        leaf = f"0003:{vid:04X}:{pid:04X}.{number + 1:04X}"
        device = f"sys/devices/pci0000:00/0000:00:14.0/usb1/{usb}/{usb}:1.0/{leaf}"
        driver_line = f"DRIVER={driver}\n" if driver else ""
        self.write(
            f"{device}/uevent",
            f"{driver_line}HID_ID=0003:{vid:08X}:{pid:08X}\nHID_NAME={name}\n"
            f"HID_PHYS=usb-0000:00:14.0-{usb}/input0\nHID_UNIQ={uniq}\n",
        )
        self.write(f"{device}/report_descriptor", descriptor)
        self.link(f"{device}/subsystem", "sys/bus/hid")
        self.link(f"sys/bus/hid/devices/{leaf}", device)
        raw = f"{device}/hidraw/hidraw{number}"
        self.write(f"{raw}/dev", f"240:{number}\n")
        self.write(f"{raw}/uevent", f"MAJOR=240\nMINOR={number}\nDEVNAME=hidraw{number}\n")
        self.link(f"{raw}/subsystem", "sys/class/hidraw")
        self.link(f"{raw}/device", device)
        self.link(f"sys/class/hidraw/hidraw{number}", raw)
        self.write(f"run/udev/data/c240:{number}", "I:1000000\n")
        self.write(f"dev/hidraw{number}", "")
        return device


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("root")
    parser.add_argument("--pads", type=int, default=32)
    parser.add_argument("--tritons", type=int, default=0)
    parser.add_argument("--desk", type=int, default=15)
    parser.add_argument("--clones", type=int, help="danstick's own clones (default: one a pad)")
    parser.add_argument("--mirrors", type=int, default=0, help="Steam Virtual Gamepads")
    parser.add_argument("--deck", action="store_true", help="a Deck's controls, held by Steam")
    args = parser.parse_args()
    tree = Tree(args.root)
    tree.write("run/udev/control", "")
    os.makedirs(os.path.join(args.root, "sys/bus/hid/devices"), exist_ok=True)
    os.makedirs(os.path.join(args.root, "sys/class/hidraw"), exist_ok=True)
    for index in range(args.desk):
        parent = f"sys/devices/platform/i8042/serio{index}"
        phys = f"isa0060/serio{index}/input0"
        if index % 2 == 0:
            caps = {"ev": "120013", "key": KEYBOARD_KEYS}
            tree.input(parent, f"Desk Keyboard {index}", phys, "", 1, 1, caps, ["ID_INPUT_KEYBOARD"])
        else:
            caps = {"ev": "17", "key": MOUSE_KEYS, "rel": "903"}
            tree.input(parent, f"Desk Mouse {index}", phys, "", 2, 1, caps, ["ID_INPUT_MOUSE"])
    for index in range(args.pads):
        usb = f"1-{index + 1}"
        uniq = f"aa:bb:cc:00:00:{index:02x}"
        name = f"Fake Wireless Controller {index:02}"
        parent = tree.hid(usb, 0x054C, 0x0CE6, name, uniq, "playstation")
        phys = f"usb-0000:00:14.0-{index + 1}/input0"
        ids = (0x054C, 0x0CE6)
        pad = {"ev": "20000b", "key": PAD_KEYS, "abs": "3003f", "ff": "107030000 0"}
        tree.input(parent, name, phys, uniq, *ids, pad, ["ID_INPUT_JOYSTICK"])
        sensor = {"ev": "19", "abs": "3f"}
        tree.input(parent, name + " Motion Sensors", phys, uniq, *ids, sensor, ["ID_INPUT_ACCELEROMETER"])
        mouse = {"ev": "b", "key": MOUSE_KEYS, "abs": "2608000 3"}
        tree.input(parent, name + " Touchpad", phys, uniq, *ids, mouse, ["ID_INPUT_TOUCHPAD"])
        keys = {"ev": "120013", "key": KEYBOARD_KEYS}
        tree.input(parent, name + " Keyboard", phys, uniq, *ids, keys, ["ID_INPUT_KEYBOARD"])
    for index in range(args.pads if args.clones is None else args.clones):
        caps = {"ev": "20000b", "key": PAD_KEYS, "abs": "3003f"}
        tree.input(
            "sys/devices/virtual",
            f"danstick Player {index + 1}",
            f"danstick/{index + 1}",
            "",
            0x045E,
            0x028E,
            caps,
            ["ID_INPUT_JOYSTICK"],
        )
    for index in range(args.tritons):
        usb = f"2-{index + 1}"
        tree.hid(usb, 0x28DE, 0x1302, "Valve Steam Controller", f"T{index:04}", "", TRITON_DESCRIPTOR)
    for index in range(args.mirrors):
        caps = {"ev": "20000b", "key": PAD_KEYS, "abs": "3003f"}
        name = f"Microsoft X-Box 360 pad {index}"
        tree.input("sys/devices/virtual", name, "", "", 0x28DE, 0x11FF, caps, ["ID_INPUT_JOYSTICK"])
    if args.deck:
        for interface in range(3):
            tree.hid(f"3-{interface + 1}", 0x28DE, 0x1205, "Valve Software Steam Deck Controller", "", "hid-steam")
    print(f"{tree.event} event nodes, {tree.hidraw} hidraw nodes under {args.root}")


if __name__ == "__main__":
    main()
