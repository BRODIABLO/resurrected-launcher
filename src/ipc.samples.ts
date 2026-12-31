// One sample of everything Rust sends (#427). `tsc` checks the JSON below against `src/ipc.ts`, and the Rust test
// in `src-tauri/src/app/ipc_samples.rs` reads it from this file and compares it with what Rust serializes. So it
// stays plain JSON; when that test fails, it prints the JSON to put here.
import type {
  AccountStatus,
  AlphaAccess,
  AlphaChallenges,
  AlphaKeptReason,
  AlphaLeagueStatus,
  AlphaSync,
  AlphaUpdateResult,
  CatalogState,
  Conflict,
  DiagnosticsPreview,
  Folder,
  GameLocation,
  Inspection,
  InstalledRelease,
  LauncherUpdateStatus,
  LoaderGuidance,
  NewsState,
  OperationKind,
  OperationOutcome,
  OperationRequest,
  Phase,
  PingResponse,
  ProductState,
  ProgressEvent,
  Readiness,
  Recovery,
  ReleaseNotes,
  SocialLink,
  TrayRequest,
  Versioned,
} from "./ipc";

/** Every member set, optional ones too, so one that Rust no longer sends fails. */
type Full<T> = T extends readonly (infer U)[] ? Full<U>[] : T extends object ? { [K in keyof T]-?: Full<T[K]> } : T;
/** Every name of a string union. */
type Names<T extends string> = { [K in T]: K };
/** Every variant of a union by its `D` member. */
type Variants<T, D extends keyof T> = { [K in T[D] & string]: Full<Extract<T, { [P in D]: K }>> };
/** All members set, then the nullable ones null. */
type Nullable<T> = [Full<T>, T];

interface Samples {
  Versioned: Full<Versioned<PingResponse>>;
  OperationKind: Names<OperationKind>;
  OperationRequest: Full<OperationRequest>;
  GameStore: Names<GameLocation["store"]>;
  Readiness: Variants<Readiness, "status">;
  CatalogState: Variants<CatalogState, "status">;
  InstalledRelease: Nullable<InstalledRelease>;
  LoaderGuidance: Nullable<LoaderGuidance>;
  ProductState: Nullable<ProductState>;
  StartupFailed: Nullable<NonNullable<ProductState["startup_failed"]>>;
  Conflict: Variants<Conflict, "type">;
  Inspection: Full<Inspection>;
  Phase: Names<Phase>;
  ProgressEvent: Nullable<ProgressEvent>;
  OperationOutcome: Variants<OperationOutcome, "status">;
  Recovery: Names<Recovery>;
  ReleaseNotes: Nullable<ReleaseNotes>;
  Folder: Names<Folder>;
  DiagnosticsPreview: Full<DiagnosticsPreview>;
  TrayRequest: { [K in TrayRequest["action"]]: Full<TrayRequest> };
  LauncherUpdateStatus: Variants<LauncherUpdateStatus, "phase">;
  NewsState: Variants<NewsState, "status">;
  SocialLink: Names<SocialLink>;
  AccountStatus: Variants<AccountStatus, "state">;
  AlphaAccess: Variants<AlphaAccess, "status">;
  AlphaKeptReason: Names<AlphaKeptReason>;
  AlphaSync: Variants<AlphaSync, "state">;
  AlphaLeagueStatus: Variants<AlphaLeagueStatus, "state">;
  AlphaLeagueStatusEmpty: AlphaLeagueStatus;
  AlphaUpdateResult: Full<AlphaUpdateResult>;
  AlphaChallenges: Nullable<AlphaChallenges>;
}

export default {
  "AccountStatus": {
    "signed_in": {
      "account_id": "acct-1",
      "display_name": "Ann",
      "state": "signed_in"
    },
    "signed_out": {
      "state": "signed_out"
    },
    "signing_in": {
      "state": "signing_in"
    },
    "unavailable": {
      "state": "unavailable"
    }
  },
  "AlphaAccess": {
    "eligible": {
      "status": "eligible"
    },
    "not_eligible": {
      "status": "not_eligible"
    },
    "signed_out": {
      "status": "signed_out"
    },
    "unavailable": {
      "retry_after": null,
      "status": "unavailable"
    }
  },
  "AlphaChallenges": [
    {
      "build": "pd2r-alpha-0.8.1",
      "catalog": {
        "revision": 1,
        "sha256": "01"
      },
      "completed": 1,
      "end": "2027-03-01T00:00:00Z",
      "facts": {
        "kills": 1
      },
      "frozen": false,
      "objectives": [
        {
          "done": true,
          "id": "obj",
          "label": "Objective",
          "target": 1,
          "value": 1
        }
      ],
      "rewards": [
        {
          "id": "tier",
          "label": "Tier",
          "objectives": 1,
          "reward": "badge",
          "unlocked": true
        }
      ],
      "season": "s1"
    },
    {
      "build": "pd2r-alpha-0.8.1",
      "catalog": {
        "revision": 1,
        "sha256": "01"
      },
      "completed": 1,
      "end": null,
      "facts": {
        "kills": 1
      },
      "frozen": false,
      "objectives": [
        {
          "done": true,
          "id": "obj",
          "label": "Objective",
          "target": 1,
          "value": 1
        }
      ],
      "rewards": [
        {
          "id": "tier",
          "label": "Tier",
          "objectives": 1,
          "reward": null,
          "unlocked": true
        }
      ],
      "season": "s1"
    }
  ],
  "AlphaKeptReason": {
    "access_lost": "access_lost",
    "conflict": "conflict",
    "rejected": "rejected",
    "season_closed": "season_closed"
  },
  "AlphaLeagueStatus": {
    "available": {
      "account_id": "acct-1",
      "eligible_until": 1,
      "public_standings": {
        "fetched_at": 1,
        "hardcore": [
          {
            "character": "Hero",
            "class": "Druid",
            "fallen": false,
            "level": 3,
            "rank": 1
          }
        ],
        "season": "s1",
        "softcore": [
          {
            "character": "Hero",
            "class": "Druid",
            "fallen": false,
            "level": 3,
            "rank": 1
          }
        ]
      },
      "season": "s1",
      "state": "available",
      "sync": {
        "state": "none"
      },
      "update_available": true
    },
    "unavailable": {
      "state": "unavailable"
    }
  },
  "AlphaLeagueStatusEmpty": {
    "account_id": null,
    "eligible_until": null,
    "public_standings": null,
    "season": null,
    "state": "available",
    "sync": {
      "state": "none"
    },
    "update_available": false
  },
  "AlphaSync": {
    "committed": {
      "at": 1,
      "state": "committed"
    },
    "kept_local": {
      "reason": null,
      "state": "kept_local"
    },
    "none": {
      "state": "none"
    },
    "pending": {
      "retry_after": null,
      "state": "pending"
    }
  },
  "AlphaUpdateResult": {
    "alpha_updated": true,
    "display_version": "0.8.1",
    "release_id": "pd2r-alpha-0.8.1",
    "standard_updated": true
  },
  "CatalogState": {
    "failed": {
      "error": {
        "code": "download_failed",
        "message": "timeout"
      },
      "status": "failed"
    },
    "not_refreshed": {
      "status": "not_refreshed"
    },
    "refreshed": {
      "status": "refreshed"
    },
    "refreshing": {
      "status": "refreshing"
    }
  },
  "Conflict": {
    "setting": {
      "file": "d2rloader.toml",
      "found": null,
      "key": "console",
      "required": "false",
      "type": "setting"
    },
    "unknown_file": {
      "path": "notes.txt",
      "type": "unknown_file"
    }
  },
  "DiagnosticsPreview": {
    "never_included": [
      "passwords"
    ],
    "text": "report"
  },
  "Folder": {
    "clean_install_backup": "clean_install_backup",
    "global_plugins": "global_plugins",
    "product_plugins": "product_plugins",
    "saves": "saves",
    "settings": "settings"
  },
  "GameStore": {
    "battle_net": "battle_net",
    "unknown": "unknown"
  },
  "Inspection": {
    "backup_only": [
      "b.json"
    ],
    "conflicts": [
      {
        "path": "notes.txt",
        "type": "unknown_file"
      }
    ],
    "download_bytes": 6,
    "files_added": 3,
    "files_kept": 4,
    "files_replaced_or_removed": 1,
    "files_to_backup": 2,
    "kind": "install",
    "preserved": [
      "a.json"
    ],
    "product_id": "pd2r",
    "release": {
      "display_version": "0.8.1",
      "release_id": "pd2r-0.8.1"
    },
    "settings_reset": [
      {
        "path": "notes.txt",
        "type": "unknown_file"
      }
    ],
    "space_needed": 5,
    "token": "token"
  },
  "InstalledRelease": [
    {
      "d2r_location": "D2R",
      "display_version": "0.8.1",
      "installed_at": 1,
      "manifest_sha256": "0101010101010101010101010101010101010101010101010101010101010101",
      "packed_archive": {
        "sha256": "0202020202020202020202020202020202020202020202020202020202020202",
        "size": 2
      },
      "product_id": "pd2r",
      "release_id": "pd2r-0.8.1",
      "verified": true
    },
    {
      "d2r_location": null,
      "display_version": "0.8.1",
      "installed_at": 1,
      "manifest_sha256": "0101010101010101010101010101010101010101010101010101010101010101",
      "product_id": "pd2r",
      "release_id": "pd2r-0.8.1",
      "verified": true
    }
  ],
  "LauncherUpdateStatus": {
    "available": {
      "current": "0.2.4",
      "next": "0.2.5",
      "phase": "available"
    },
    "download_failed": {
      "current": "0.2.4",
      "next": "0.2.5",
      "phase": "download_failed"
    },
    "downloading": {
      "current": "0.2.4",
      "next": "0.2.5",
      "percent": 9,
      "phase": "downloading"
    },
    "quitting": {
      "current": "0.2.4",
      "next": "0.2.5",
      "phase": "quitting"
    },
    "ready": {
      "current": "0.2.4",
      "next": "0.2.5",
      "phase": "ready"
    },
    "restarting": {
      "current": "0.2.4",
      "next": "0.2.5",
      "phase": "restarting"
    },
    "signature_rejected": {
      "current": "0.2.4",
      "next": "0.2.5",
      "phase": "signature_rejected"
    },
    "up_to_date": {
      "current": "0.2.4",
      "phase": "up_to_date"
    },
    "updated": {
      "current": "0.2.4",
      "notes": "0.2.5",
      "phase": "updated"
    }
  },
  "LoaderGuidance": [
    {
      "allowed": [
        "1.4.x"
      ],
      "download_page": "https://example.invalid/loader",
      "found": "1.3.1",
      "needed_by": [
        "pd2r"
      ]
    },
    {
      "allowed": [
        "1.4.x"
      ],
      "download_page": "https://example.invalid/loader",
      "found": null,
      "needed_by": [
        "pd2r"
      ]
    }
  ],
  "NewsState": {
    "offline": {
      "status": "offline"
    },
    "ok": {
      "items": [
        {
          "published": "2026-12-01",
          "summary": "Summary",
          "tag": "Guide",
          "title": "Title"
        }
      ],
      "status": "ok"
    }
  },
  "OperationKind": {
    "adopt": "adopt",
    "clean_install": "clean_install",
    "install": "install",
    "repair": "repair",
    "uninstall": "uninstall",
    "update": "update"
  },
  "OperationOutcome": {
    "cancelled": {
      "kind": "install",
      "product_id": "pd2r",
      "status": "cancelled"
    },
    "failed": {
      "error": {
        "code": "download_failed",
        "message": "timeout"
      },
      "kind": "install",
      "product_id": "pd2r",
      "status": "failed"
    },
    "succeeded": {
      "kind": "install",
      "product_id": "pd2r",
      "report": {
        "clean_install_backups": [
          "D2R/mods/backup"
        ],
        "preserved": [
          "lootfilter.json"
        ],
        "remaining": [
          "notes.txt"
        ]
      },
      "status": "succeeded"
    }
  },
  "OperationRequest": {
    "consent_clean_install": false,
    "kind": "install",
    "product_id": "pd2r",
    "record_only": false
  },
  "Phase": {
    "activating": "activating",
    "cleaning_up": "cleaning_up",
    "committing": "committing",
    "downloading": "downloading",
    "extracting": "extracting",
    "launching": "launching",
    "packing": "packing",
    "planning": "planning",
    "recovering": "recovering",
    "reusing": "reusing",
    "verifying": "verifying"
  },
  "ProductState": [
    {
      "cancelling": false,
      "catalog": {
        "status": "not_refreshed"
      },
      "coming_soon": false,
      "installed": {
        "d2r_location": "D2R",
        "display_version": "0.8.1",
        "installed_at": 1,
        "manifest_sha256": "0101010101010101010101010101010101010101010101010101010101010101",
        "packed_archive": {
          "sha256": "0202020202020202020202020202020202020202020202020202020202020202",
          "size": 2
        },
        "product_id": "pd2r",
        "release_id": "pd2r-0.8.1",
        "verified": true
      },
      "loader_guidance": {
        "allowed": [
          "1.4.x"
        ],
        "download_page": "https://example.invalid/loader",
        "found": "1.3.1",
        "needed_by": [
          "pd2r"
        ]
      },
      "location": {
        "build": "3.4.95032",
        "installed_products": [
          "pd2r"
        ],
        "path": "D2R",
        "store": "battle_net"
      },
      "mod_missing": false,
      "product_id": "pd2r",
      "readiness": {
        "status": "ready"
      },
      "recommended": {
        "display_version": "0.8.1",
        "release_id": "pd2r-0.8.1"
      },
      "running": "install",
      "running_game": {
        "image": "D2R/D2R.exe",
        "pid": 7,
        "since": 1
      },
      "running_product": "pd2r",
      "startup_failed": {
        "exit_code": 1
      }
    },
    {
      "cancelling": false,
      "catalog": {
        "status": "not_refreshed"
      },
      "coming_soon": false,
      "installed": null,
      "loader_guidance": null,
      "location": null,
      "mod_missing": false,
      "product_id": "pd2r",
      "readiness": {
        "status": "ready"
      },
      "recommended": null,
      "running": null,
      "running_game": null,
      "running_product": null,
      "startup_failed": null
    }
  ],
  "ProgressEvent": [
    {
      "boundary": "transaction_opened",
      "bytes_done": 1,
      "bytes_total": 2,
      "files_done": 3,
      "files_total": 4,
      "kind": "install",
      "phase": "downloading",
      "product_id": "pd2r"
    },
    {
      "boundary": null,
      "bytes_done": null,
      "bytes_total": null,
      "files_done": null,
      "files_total": null,
      "kind": "install",
      "phase": "downloading",
      "product_id": "pd2r"
    }
  ],
  "Readiness": {
    "build_unsupported": {
      "found": "3.5.1",
      "status": "build_unsupported",
      "update_fixes": true
    },
    "d2r_missing": {
      "status": "d2r_missing"
    },
    "loader_missing": {
      "status": "loader_missing"
    },
    "loader_modified": {
      "file": "D2RLoader.exe",
      "status": "loader_modified",
      "update_fixes": true,
      "version": "1.4.0"
    },
    "loader_unsupported": {
      "allowed": [
        "1.4.x"
      ],
      "found": "1.3.1",
      "status": "loader_unsupported",
      "update_fixes": true
    },
    "not_installed": {
      "status": "not_installed"
    },
    "ready": {
      "status": "ready"
    },
    "recovery_required": {
      "status": "recovery_required"
    },
    "repair_needed": {
      "status": "repair_needed"
    },
    "running": {
      "since": 1,
      "status": "running"
    },
    "update_available": {
      "status": "update_available"
    }
  },
  "Recovery": {
    "nothing": "nothing",
    "rolled_back": "rolled_back",
    "rolled_forward": "rolled_forward"
  },
  "ReleaseNotes": [
    {
      "display_version": "0.8.1",
      "header_image": "https://github.com/example.png",
      "notes": "Notes",
      "release_date": "2026-12-01",
      "release_id": "pd2r-0.8.1",
      "status": "alpha"
    },
    {
      "display_version": "0.8.1",
      "header_image": null,
      "notes": null,
      "release_date": "2026-12-01",
      "release_id": "pd2r-0.8.1",
      "status": "alpha"
    }
  ],
  "SocialLink": {
    "account": "account",
    "discord": "discord",
    "github": "github",
    "kofi": "kofi",
    "wheel": "wheel",
    "wiki": "wiki"
  },
  "StartupFailed": [
    {
      "exit_code": 1
    },
    {
      "exit_code": null
    }
  ],
  "TrayRequest": {
    "quit_while_busy": {
      "action": "quit_while_busy",
      "error": null,
      "product_id": "pd2r"
    },
    "show_what_happened": {
      "action": "show_what_happened",
      "error": {
        "code": "download_failed",
        "message": "timeout"
      },
      "product_id": "pd2r"
    }
  },
  "Versioned": {
    "contract_version": 2,
    "data": {
      "app_version": "0.2.4",
      "display_name": "Example Launcher"
    }
  }
} satisfies Samples;
