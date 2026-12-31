"""Check public launcher release inputs offline. Never print their values."""
import argparse
import os
import re
from pathlib import Path


# Compiled into every installed launcher, so a release can never move off it.
SERVICE_URL = "https://api.projectd2r.com"

BUILDS = {
    0: "Standard only (account sign-in and Alpha disabled)",
    1: "Release inputs validated for Standard + account sign-in (no season, Alpha disabled)",
    2: "Release inputs validated for Standard + Alpha",
}


def validate(url, season, require_alpha, require_account=""):
    """The variables to compile in: none, the service, or the service and the season."""
    for name, value in [("PROJECT_REQUIRE_ALPHA", require_alpha), ("PROJECT_REQUIRE_ACCOUNT", require_account)]:
        if value not in ("", "true", "false"):
            raise ValueError(f"{name} must be true, false or unset")
    alpha = require_alpha == "true"
    if alpha and require_account == "false":
        raise ValueError("Alpha needs account sign-in: PROJECT_REQUIRE_ACCOUNT cannot be false")
    # Each ships only when asked for: the other two variables stay set between releases.
    if not alpha and require_account != "true":
        return {}
    if not url or (alpha and not season):
        raise ValueError("Account sign-in requires PROJECT_ACCOUNT_URL; Alpha also requires PROJECT_ALPHA_SEASON")
    if url != SERVICE_URL:
        raise ValueError(f"PROJECT_ACCOUNT_URL must be exactly {SERVICE_URL}")
    if not alpha:
        return {"PROJECT_ACCOUNT_URL": url}
    # PD2R plugin/core-rules/alpha/challenge_facts.h, ValidSeason.
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,39}", season):
        raise ValueError("Invalid PROJECT_ALPHA_SEASON")
    return {"PROJECT_ACCOUNT_URL": url, "PROJECT_ALPHA_SEASON": season}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require-alpha", action="store_true")
    parser.add_argument("--github-env", type=Path)
    args = parser.parse_args()
    try:
        compiled = validate(
            os.getenv("PROJECT_ACCOUNT_URL", ""),
            os.getenv("PROJECT_ALPHA_SEASON", ""),
            "true" if args.require_alpha else os.getenv("PROJECT_REQUIRE_ALPHA", ""),
            os.getenv("PROJECT_REQUIRE_ACCOUNT", ""),
        )
    except ValueError as error:
        parser.error(str(error))
    if compiled and args.github_env:
        with args.github_env.open("a", encoding="utf-8") as output:
            output.writelines(f"{name}={value}\n" for name, value in compiled.items())
    print(BUILDS[len(compiled)])
