#!/usr/bin/env python3
"""Checks that R8 kept, under their own names, what is reached by name at run time.

    check-r8-keeps.py APK MAPPING USAGE

The release APK is minified by R8, which renames whatever its keep rules
(app/proguard-rules.pro) do not keep. Three things are found by name, not
linked, so a rename shows only as a crash on the first call:

- `ai.river.pilot.kit.MobileCore.installAndroidContext(Object)`, which River Pilot's
  native library binds from its JNI_OnLoad with RegisterNatives, by class,
  method name and signature;
- the UniFFI binding (`uniffi.river_pilot_mobile_ffi`), whose functions, structures
  and callbacks JNA finds by reflection;
- JNA's own classes (`com.sun.jna`), which its native library looks up by name.

It fails when R8's mapping (MAPPING, `mapping.txt`) shows a class or member of
the binding or of JNA renamed (R8's own synthetic classes aside, which nothing
reaches by name), when R8's list of what it removed (USAGE, `usage.txt`) names
a class or member of either, when any of the classes the app needs is missing
from the mapping, or when the APK's dex does not define MobileCore's method as
a static native method under that name and signature.
"""

import struct
import sys
import zipfile
from typing import Dict, Iterator, List, Set, Tuple

BINDING = "uniffi.river_pilot_mobile_ffi."
JNA = "com.sun.jna."
MOBILE_CORE = "ai.river.pilot.kit.MobileCore"
# Classes that must survive at all: one the app calls, one JNA's native code needs.
REQUIRED = {
    MOBILE_CORE,
    BINDING + "PhoneClient",
    BINDING + "Session",
    JNA + "Native",
    JNA + "Structure",
    JNA + "Callback",
}
HOOK = ("installAndroidContext", "(Ljava/lang/Object;)V")
ACC_STATIC, ACC_NATIVE = 0x8, 0x100


def watched(name: str) -> bool:
    return name.startswith(BINDING) or name.startswith(JNA) or name == MOBILE_CORE


def synthetic(name: str) -> bool:
    """A class R8 made itself (an outline or a lambda), which no code names."""
    return "$$ExternalSynthetic" in name or "$$InternalSynthetic" in name or "$$Lambda" in name


def made_by_the_compiler(member: str) -> bool:
    """An accessor or a lambda Kotlin or R8 made itself, which no code names."""
    return member.startswith("access$") or member.startswith("$r8$") or member.startswith("lambda$")


def mapping_problems(mapping: str) -> List[str]:
    found: List[str] = []
    seen: Set[str] = set()
    # Each watched class's members: the names R8 gave each. A kept member keeps its own name on
    # at least one line; R8 also lists a method inlined into another under that other's name.
    members: Dict[str, Dict[str, Set[str]]] = {}
    current = None
    for line in mapping.splitlines():
        # R8's metadata comments, at any indent.
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not line.startswith(" "):
            original, renamed = line.rstrip(":").split(" -> ")
            seen.add(original)
            current = original if watched(original) and not synthetic(original) else None
            if current is not None:
                members.setdefault(current, {})
                if renamed != original:
                    found.append(f"{original}: renamed to {renamed}")
            continue
        if current is None:
            continue
        left, renamed = line.strip().split(" -> ")
        # "1:6:void name(args):14:14", or a field's "type name".
        signature = left.split("(")[0]
        name = signature.split(":")[-1].split(" ")[-1]
        # A method inlined here from another class is named by that class: not this one's member.
        if "." in name or made_by_the_compiler(name):
            continue
        members[current].setdefault(name, set()).add(renamed)
    for owner in sorted(members):
        for name, names in sorted(members[owner].items()):
            if name not in names:
                found.append(f"{owner}.{name}: renamed to {', '.join(sorted(names))}")
    for required in sorted(REQUIRED - seen):
        found.append(f"{required}: not in the APK")
    return found


def usage_problems(usage: str) -> List[str]:
    """What R8 removed of the binding or of JNA: a class whole (its name alone on a line), or a
    member of a class it kept (indented, under the class's name and a colon). MobileCore's keep
    holds only its hook, which `hook_problems` checks in the dex: its other members may go."""
    found: List[str] = []
    current = None
    for line in usage.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if not line.startswith((" ", "\t")):
            name = line.strip()
            kept = name.endswith(":")
            name = name.rstrip(":")
            reached = name.startswith(BINDING) or name.startswith(JNA)
            current = name if reached and not synthetic(name) else None
            if current is not None and not kept:
                found.append(f"{name}: removed")
            continue
        if current is None:
            continue
        member = line.strip()
        # "public final void cancel()", or a field's "public static final int $stable".
        name = member.split("(")[0].split(" ")[-1]
        # A class initializer is run by the VM, never looked up by name: R8 folds a trivial one
        # into its constant fields, which no keep rule's wildcard keeps it from.
        if name == "<clinit>" or made_by_the_compiler(name):
            continue
        found.append(f"{current}: removed {member}")
    return found


def uleb128(data: bytes, at: int) -> Tuple[int, int]:
    value, shift = 0, 0
    while True:
        byte = data[at]
        at += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, at
        shift += 7


def string(data: bytes, ids_off: int, index: int) -> str:
    (offset,) = struct.unpack_from("<I", data, ids_off + 4 * index)
    _, at = uleb128(data, offset)
    end = data.index(b"\0", at)
    return data[at:end].decode("utf-8", "replace")


def direct_methods(dex: bytes) -> Iterator[Tuple[str, str, str, int]]:
    """Each direct method a dex file defines: its class descriptor, name, signature and flags."""
    (string_ids_off,) = struct.unpack_from("<I", dex, 0x3C)
    (type_ids_off,) = struct.unpack_from("<I", dex, 0x44)
    (proto_ids_off,) = struct.unpack_from("<I", dex, 0x4C)
    (method_ids_off,) = struct.unpack_from("<I", dex, 0x5C)
    class_defs_size, class_defs_off = struct.unpack_from("<II", dex, 0x60)

    def type_name(index: int) -> str:
        (descriptor,) = struct.unpack_from("<I", dex, type_ids_off + 4 * index)
        return string(dex, string_ids_off, descriptor)

    def method(index: int) -> Tuple[str, str]:
        class_idx, proto_idx, name_idx = struct.unpack_from("<HHI", dex, method_ids_off + 8 * index)
        _, return_idx, params_off = struct.unpack_from("<III", dex, proto_ids_off + 12 * proto_idx)
        params: List[str] = []
        if params_off:
            (count,) = struct.unpack_from("<I", dex, params_off)
            params = [type_name(struct.unpack_from("<H", dex, params_off + 4 + 2 * i)[0]) for i in range(count)]
        return string(dex, string_ids_off, name_idx), "(" + "".join(params) + ")" + type_name(return_idx)

    for i in range(class_defs_size):
        class_idx, _, _, _, _, _, data_off, _ = struct.unpack_from("<8I", dex, class_defs_off + 32 * i)
        if not data_off:
            continue
        descriptor = type_name(class_idx)
        at = data_off
        static_fields, at = uleb128(dex, at)
        instance_fields, at = uleb128(dex, at)
        direct, at = uleb128(dex, at)
        _, at = uleb128(dex, at)
        for _ in range(2 * (static_fields + instance_fields)):
            _, at = uleb128(dex, at)
        index = 0
        for _ in range(direct):
            diff, at = uleb128(dex, at)
            flags, at = uleb128(dex, at)
            _, at = uleb128(dex, at)
            index += diff
            name, signature = method(index)
            yield descriptor, name, signature, flags


def hook_problems(apk_path: str) -> List[str]:
    descriptor = "L" + MOBILE_CORE.replace(".", "/") + ";"
    found: Dict[Tuple[str, str], int] = {}
    with zipfile.ZipFile(apk_path) as apk:
        for entry in apk.namelist():
            if entry.startswith("classes") and entry.endswith(".dex"):
                for owner, name, signature, flags in direct_methods(apk.read(entry)):
                    if owner == descriptor:
                        found[(name, signature)] = flags
    flags = found.get(HOOK)
    if flags is None:
        return [f"{MOBILE_CORE}.{HOOK[0]}{HOOK[1]}: not defined in the APK's dex"]
    if flags & (ACC_STATIC | ACC_NATIVE) != ACC_STATIC | ACC_NATIVE:
        return [f"{MOBILE_CORE}.{HOOK[0]}{HOOK[1]}: not a static native method"]
    return []


def main() -> None:
    if len(sys.argv) != 4:
        sys.exit("usage: check-r8-keeps.py APK MAPPING USAGE")
    with open(sys.argv[2], encoding="utf-8") as mapping, open(sys.argv[3], encoding="utf-8") as usage:
        found = mapping_problems(mapping.read()) + usage_problems(usage.read()) + hook_problems(sys.argv[1])
    for problem in found[:50]:
        print(problem, file=sys.stderr)
    if len(found) > 50:
        print(f"... and {len(found) - 50} more", file=sys.stderr)
    if found:
        sys.exit(1)
    print(f"{sys.argv[1]} keeps the names its native library and JNA reach at run time")


if __name__ == "__main__":
    main()
