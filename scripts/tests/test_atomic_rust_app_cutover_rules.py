from __future__ import annotations

import sys
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS_DIR))

from atomic_rust_app_cutover_rules import (  # noqa: E402
    has_direct_jni_dependency,
    has_jni_rust_usage,
)


class DirectJniDependencyPatternTests(unittest.TestCase):
    def test_matches_dependency_with_spaces(self) -> None:
        self.assertTrue(has_direct_jni_dependency('[dependencies]\\njni = "0.21"\\n'))

    def test_matches_dependency_with_tabs_and_inline_table(self) -> None:
        self.assertTrue(has_direct_jni_dependency("[dependencies]\\n\\tjni\\t= { version = \"0.21\" }\\n"))

    def test_does_not_match_similarly_named_dependency(self) -> None:
        self.assertFalse(has_direct_jni_dependency('[dependencies]\\njni_support = "1"\\n'))


class RustJniUsagePatternTests(unittest.TestCase):
    def test_matches_indented_use_statement(self) -> None:
        self.assertTrue(has_jni_rust_usage("    use jni::objects::JObject;\\n"))

    def test_matches_extern_crate_statement(self) -> None:
        self.assertTrue(has_jni_rust_usage("\\textern crate jni;\\n"))

    def test_matches_qualified_jni_and_java_vm_references(self) -> None:
        self.assertTrue(has_jni_rust_usage("let vm = jni::JavaVM::new(args);"))
        self.assertTrue(has_jni_rust_usage("fn attach(vm: &JavaVM) {}"))

    def test_does_not_match_native_activity_android_apis(self) -> None:
        source = (
            "use android_activity::AndroidApp;\\n"
            "use ndk::native_window::NativeWindow;\\n"
            "fn run(app: AndroidApp) {}\\n"
        )
        self.assertFalse(has_jni_rust_usage(source))

    def test_does_not_match_jni_text_inside_a_comment(self) -> None:
        self.assertFalse(has_jni_rust_usage("// JNI-free Rust NativeActivity entrypoint"))


if __name__ == "__main__":
    unittest.main()
