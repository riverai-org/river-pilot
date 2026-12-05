"""check-r8-keeps.py against R8 mappings and dex files that keep, and do not keep, the names
River Pilot's native library and JNA reach at run time."""

import importlib.util
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("check_r8_keeps", SCRIPTS / "check-r8-keeps.py")
check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check)

KEPT = """\
# compiler: R8
ai.river.pilot.kit.MobileCore -> ai.river.pilot.kit.MobileCore:
# {"id":"sourceFile","fileName":"MobileCore.kt"}
    1:6:void <clinit>():14:14 -> <clinit>
uniffi.river_pilot_mobile_ffi.PhoneClient -> uniffi.river_pilot_mobile_ffi.PhoneClient:
    1:4:void networkChange():20:20 -> networkChange
uniffi.river_pilot_mobile_ffi.Session -> uniffi.river_pilot_mobile_ffi.Session:
    4:27:java.lang.Object callWithHandle$kit(kotlin.jvm.functions.Function1):84:84 -> callWithHandle$kit
    1:23:java.lang.Object callWithHandle$kit(kotlin.jvm.functions.Function1):84:84 -> cancel
      # {"id":"com.android.tools.r8.residualsignature","signature":"Ltu;"}
    1:23:void cancel():134 -> cancel
    41:42:java.lang.Object uniffi.river_pilot_mobile_ffi.RiverPilot_mobile_ffiKt.uniffiRustCall(kotlin.jvm.functions.Function1):318:318 -> cancel
    1:3:java.util.concurrent.atomic.AtomicLong access$getCallCounter$p(uniffi.river_pilot_mobile_ffi.Session):28 -> a
    1:5:Unit $r8$lambda$9q6_8aeY8(long):0:0 -> b
    long handle -> handle
uniffi.river_pilot_mobile_ffi.Session$$ExternalSyntheticLambda7 -> oe2:
com.sun.jna.Native -> com.sun.jna.Native:
com.sun.jna.Structure -> com.sun.jna.Structure:
com.sun.jna.Structure$$ExternalSyntheticLambda1 -> rl2:
com.sun.jna.Callback -> com.sun.jna.Callback:
ai.river.pilot.ui.ThreadScreen -> a.b:
    void render() -> c
"""


# What R8 removed: unrelated code only, a class whole and a member of a class it kept.
USAGE = """\
androidx.compose.foundation.Unused
ai.river.pilot.ui.Theme:
    public final void unusedColor()
"""


def dex(methods):
    """A minimal dex file defining `methods`: (class descriptor, name, parameter descriptors,
    return descriptor, access flags), each as a direct method."""
    strings = sorted({s for m in methods for s in (m[0], m[1], m[3], *m[2])})
    types = sorted({s for m in methods for s in (m[0], m[3], *m[2])})
    protos = sorted({(m[3], tuple(m[2])) for m in methods})
    method_ids = sorted({(types.index(m[0]), protos.index((m[3], tuple(m[2]))), strings.index(m[1])) for m in methods})
    classes = sorted({m[0] for m in methods})
    header = 0x70
    string_ids_off = header
    type_ids_off = string_ids_off + 4 * len(strings)
    proto_ids_off = type_ids_off + 4 * len(types)
    method_ids_off = proto_ids_off + 12 * len(protos)
    class_defs_off = method_ids_off + 8 * len(method_ids)
    data_off = class_defs_off + 32 * len(classes)
    data = bytearray()

    def uleb(value):
        out = bytearray()
        while True:
            byte = value & 0x7F
            value >>= 7
            out.append(byte | (0x80 if value else 0))
            if not value:
                return bytes(out)

    string_offsets = []
    for text in strings:
        string_offsets.append(data_off + len(data))
        data += uleb(len(text)) + text.encode() + b"\0"
    param_offsets = []
    for _, params in protos:
        while (data_off + len(data)) % 4:
            data.append(0)
        if not params:
            param_offsets.append(0)
            continue
        param_offsets.append(data_off + len(data))
        data += struct.pack("<I", len(params)) + b"".join(struct.pack("<H", types.index(p)) for p in params)
    class_data_offsets = []
    for owner in classes:
        mine = sorted(
            (method_ids.index((types.index(m[0]), protos.index((m[3], tuple(m[2]))), strings.index(m[1]))), m[4])
            for m in methods
            if m[0] == owner
        )
        class_data_offsets.append(data_off + len(data))
        data += uleb(0) + uleb(0) + uleb(len(mine)) + uleb(0)
        previous = 0
        for index, flags in mine:
            data += uleb(index - previous) + uleb(flags) + uleb(0)
            previous = index
    body = bytearray(header)
    struct.pack_into("<II", body, 0x38, len(strings), string_ids_off)
    struct.pack_into("<II", body, 0x40, len(types), type_ids_off)
    struct.pack_into("<II", body, 0x48, len(protos), proto_ids_off)
    struct.pack_into("<II", body, 0x58, len(method_ids), method_ids_off)
    struct.pack_into("<II", body, 0x60, len(classes), class_defs_off)
    body += b"".join(struct.pack("<I", o) for o in string_offsets)
    body += b"".join(struct.pack("<I", strings.index(t)) for t in types)
    body += b"".join(
        struct.pack("<III", 0, types.index(ret), param_offsets[i]) for i, (ret, _) in enumerate(protos)
    )
    body += b"".join(struct.pack("<HHI", *m) for m in method_ids)
    body += b"".join(
        struct.pack("<8I", types.index(owner), 0, 0, 0, 0, 0, class_data_offsets[i], 0)
        for i, owner in enumerate(classes)
    )
    return bytes(body + data)


MOBILE_CORE = "Lai/river/pilot/kit/MobileCore;"
HOOK = (MOBILE_CORE, "installAndroidContext", ["Ljava/lang/Object;"], "V", 0x8 | 0x100 | 0x1)


class CheckR8KeepsTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="river-pilot check-r8-keeps-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def run_check(self, mapping, methods, usage=USAGE):
        apk = self.root / "app.apk"
        with zipfile.ZipFile(apk, "w") as archive:
            archive.writestr("classes.dex", dex(methods))
            archive.writestr("classes2.dex", dex([("La/b;", "c", [], "V", 0x1)]))
        path = self.root / "mapping.txt"
        path.write_text(mapping)
        removed = self.root / "usage.txt"
        removed.write_text(usage)
        return subprocess.run(
            [sys.executable, str(SCRIPTS / "check-r8-keeps.py"), str(apk), str(path), str(removed)],
            capture_output=True, text=True, check=False,
        )

    def test_passes_names_kept_with_inlined_frames_and_synthetics_beside_them(self):
        result = self.run_check(KEPT, [HOOK])
        assert result.returncode == 0, result.stderr

    def test_refuses_a_renamed_binding_or_jna_class(self):
        for original, renamed in (
            ("uniffi.river_pilot_mobile_ffi.Session -> uniffi.river_pilot_mobile_ffi.Session:", "uniffi.river_pilot_mobile_ffi.Session -> a.b:"),
            ("com.sun.jna.Native -> com.sun.jna.Native:", "com.sun.jna.Native -> c.d:"),
            ("ai.river.pilot.kit.MobileCore -> ai.river.pilot.kit.MobileCore:", "ai.river.pilot.kit.MobileCore -> e.f:"),
        ):
            result = self.run_check(KEPT.replace(original, renamed), [HOOK])
            assert result.returncode == 1
            assert "renamed to" in result.stderr, result.stderr

    def test_refuses_a_renamed_member_even_beside_its_inlined_frames(self):
        mapping = KEPT.replace(
            "    4:27:java.lang.Object callWithHandle$kit(kotlin.jvm.functions.Function1):84:84 -> callWithHandle$kit",
            "    4:27:java.lang.Object callWithHandle$kit(kotlin.jvm.functions.Function1):84:84 -> d",
        ).replace("    long handle -> handle", "    long handle -> e")
        result = self.run_check(mapping, [HOOK])
        assert result.returncode == 1
        assert "uniffi.river_pilot_mobile_ffi.Session.callWithHandle$kit: renamed to cancel, d" in result.stderr
        assert "uniffi.river_pilot_mobile_ffi.Session.handle: renamed to e" in result.stderr

    def test_refuses_a_binding_or_jna_member_r8_removed(self):
        for usage, problem in (
            (
                USAGE + "uniffi.river_pilot_mobile_ffi.Session:\n    public final void cancel()\n",
                "uniffi.river_pilot_mobile_ffi.Session: removed public final void cancel()",
            ),
            (
                USAGE + "com.sun.jna.Structure:\n    protected java.util.List getFieldOrder()\n",
                "com.sun.jna.Structure: removed protected java.util.List getFieldOrder()",
            ),
        ):
            result = self.run_check(KEPT, [HOOK], usage)
            assert result.returncode == 1
            assert problem in result.stderr, result.stderr

    def test_refuses_a_binding_or_jna_class_r8_removed_whole(self):
        for name in ("uniffi.river_pilot_mobile_ffi.FfiConverterTypeDialEvent", "com.sun.jna.CallbackReference"):
            result = self.run_check(KEPT, [HOOK], USAGE + name + "\n")
            assert result.returncode == 1
            assert f"{name}: removed" in result.stderr, result.stderr

    def test_passes_removals_of_r8s_own_synthetics_class_initializers_and_other_code(self):
        usage = USAGE + (
            "uniffi.river_pilot_mobile_ffi.Session$$ExternalSyntheticLambda3\n"
            "com.sun.jna.Native$$ExternalSyntheticBUOutline0\n"
            "uniffi.river_pilot_mobile_ffi.uniffiCallbackInterfaceDeviceSigner$sign$$InternalSyntheticLambda$1$657a$0\n"
            "com.sun.jna.Pointer:\n    static void <clinit>()\n"
            # MobileCore's keep holds only its hook, which the dex check checks.
            "ai.river.pilot.kit.MobileCore:\n    public static final ai.river.pilot.kit.MobileCore INSTANCE\n"
        )
        result = self.run_check(KEPT, [HOOK], usage)
        assert result.returncode == 0, result.stderr

    def test_refuses_a_class_the_app_needs_that_is_gone(self):
        mapping = KEPT.replace("com.sun.jna.Callback -> com.sun.jna.Callback:\n", "")
        result = self.run_check(mapping, [HOOK])
        assert result.returncode == 1
        assert "com.sun.jna.Callback: not in the APK" in result.stderr

    def test_refuses_an_apk_whose_dex_lacks_the_hook_or_has_it_as_another_kind_of_method(self):
        for methods, problem in (
            ([(MOBILE_CORE, "a", ["Ljava/lang/Object;"], "V", 0x109)], "not defined in the APK's dex"),
            ([(MOBILE_CORE, "installAndroidContext", ["Landroid/content/Context;"], "V", 0x109)], "not defined in the APK's dex"),
            ([(MOBILE_CORE, "installAndroidContext", ["Ljava/lang/Object;"], "V", 0x9)], "not a static native method"),
        ):
            result = self.run_check(KEPT, methods)
            assert result.returncode == 1
            assert problem in result.stderr, result.stderr


if __name__ == "__main__":
    unittest.main()
