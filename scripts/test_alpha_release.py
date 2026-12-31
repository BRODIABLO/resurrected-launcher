"""Disposable release input checks. No service calls or signing material."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from check_alpha_release import validate


URL = "https://api.projectd2r.com"
SEASON = "fixture-1"


class ReleaseInputs(unittest.TestCase):
    def test_default_and_pair(self):
        self.assertTrue(validate(URL, SEASON, "true"))
        self.assertTrue(validate(URL, "x" * 40, "true"))
        self.assertTrue(validate(URL, "0", "true"))

    def test_standard_only_unless_asked(self):
        for inputs in [("", ""), (URL, SEASON), (URL, ""), ("", SEASON)]:
            for require in ["", "false"]:
                with self.subTest(inputs=inputs, require=require):
                    self.assertFalse(validate(*inputs, require))

    def test_an_account_build_never_gets_a_season(self):
        for season in ["", SEASON, "Not a season"]:
            for alpha in ["", "false"]:
                with self.subTest(season=season, alpha=alpha):
                    self.assertEqual(validate(URL, season, alpha, "true"), {"PROJECT_ACCOUNT_URL": URL})
        self.assertEqual(validate(URL, SEASON, "true", "true"), validate(URL, SEASON, "true"))
        self.assertFalse(validate(URL, SEASON, "", "false"))

    def test_missing_inputs(self):
        for inputs in [(URL, "", "true"), ("", SEASON, "true"), ("", "", "true"), (URL, SEASON, "yes"),
                       ("", SEASON, "", "true"), (URL, "", "", "yes"), (URL, SEASON, "true", "false")]:
            with self.subTest(inputs=inputs), self.assertRaises(ValueError):
                validate(*inputs)

    def test_only_the_permanent_service_address(self):
        for url in ["https://league.example.org", "https://192-0-2-1.example.org", "https://127.0.0.1",
                    "https://projectd2r.com", "https://staging.api.projectd2r.com", URL + ".example.org",
                    "https://user@api.projectd2r.com", "http://api.projectd2r.com", URL.upper(),
                    URL + ":443", URL + ".", URL + "/", URL + "?x", URL + "#x", URL + "\n", " " + URL]:
            with self.subTest(url=url), self.assertRaises(ValueError):
                validate(url, SEASON, "true")
            with self.subTest(url=url, build="account"), self.assertRaises(ValueError):
                validate(url, "", "", "true")

    def test_invalid_season(self):
        for season in [" ", "fixture/test", "fixture\nOTHER=x", "x" * 41, "x\n", "Upper", "-x", "x_y"]:
            with self.subTest(season=season), self.assertRaises(ValueError):
                validate(URL, season, "true")

    def test_workflow_export(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "env"
            command = [sys.executable, Path(__file__).with_name("check_alpha_release.py"),
                       "--github-env", output]
            env = dict(os.environ, PROJECT_ACCOUNT_URL="", PROJECT_ALPHA_SEASON="", PROJECT_REQUIRE_ALPHA="",
                       PROJECT_REQUIRE_ACCOUNT="")
            subprocess.run(command, env=env, check=True)
            self.assertFalse(output.exists())
            result = subprocess.run(command + ["--require-alpha"], env=env, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(output.exists())
            env.update(PROJECT_ACCOUNT_URL=URL, PROJECT_ALPHA_SEASON=SEASON)
            subprocess.run(command, env=env, check=True)
            self.assertFalse(output.exists())
            subprocess.run(command, env=dict(env, PROJECT_REQUIRE_ACCOUNT="true"), check=True)
            self.assertEqual(output.read_text(), f"PROJECT_ACCOUNT_URL={URL}\n")
            output.unlink()
            subprocess.run(command + ["--require-alpha"], env=env, check=True)
            self.assertEqual(output.read_text(), f"PROJECT_ACCOUNT_URL={URL}\nPROJECT_ALPHA_SEASON={SEASON}\n")


if __name__ == "__main__":
    unittest.main()
