#!/bin/sh
# upgrade-artifacts.sh — the non-binary half of a release (#252, #244).
#
# The upgrade builds in `target/bk-main-build` but the kernel RUNS from the main
# checkout, and it reads more from that checkout than the four binaries: its
# config files, the strategy cdylibs it `dlopen`s, and the panel's webui bundle.
# None of those used to travel with a release, so an upgrade shipped new code and
# left the old config / old strategies / old panel in place — the three ways a
# deploy could look green and behave like the previous build.
#
# This file stages all of them, reports what differs, installs them with a
# rollback copy, verifies what landed, and can undo itself. It also owns the one
# pre-build verdict the panel needs (`ua_node_modules_stale`: has the webui's
# node_modules fallen behind its lockfile?). It is SOURCED by
# `scripts/upgrade.sh`, never executed on its own, and it deliberately knows
# nothing about cargo, npm or git: every function works on directories the caller
# names, which is what lets `scripts/upgrade-propagate-test.sh` exercise the whole
# install/rollback path with no build and no network. (The panel-probe helpers
# at the bottom are the one exception that touches the network — the propagate
# test drives them with a local throwaway listener instead.)
#
# Contract — the caller exports, all paths absolute:
#   REPO_ROOT   the running checkout (what the kernel reads)
#   BUILD_WT    the production build worktree (where the build wrote)
#   STAGE       this run's staged artifacts (created by ua_stage)
#   ROLLBACK    the previous versions, for ua_rollback (created by ua_install)
#   ARTIFACTS   space-separated binary names in <REPO_ROOT>/target/release
#   DYLIB_DIRS  space-separated checkout-relative trees holding *.dylib/*.so
#   DIST_DIR    checkout-relative webui bundle directory
# and provides one reporter: `ua_die <text>` (fatal, never returns).
#
# STAGE layout: bin/<name>, dylibs/<rel_dir>/<name>, dylibs.list, dist/,
# lua_strategies/, scripts/.

# Discover every binary-producing extension under `<wt_dir>/extensions/*`
# dynamically (no hardcoded plugin whitelist). Scans each
# `extensions/*/Cargo.toml` for `[[bin]]` targets (or `src/main.rs`), setting:
#   EXT_BIN_ARTIFACTS  space-separated binary names to append to ARTIFACTS
#   EXT_BIN_PKGS       space-separated `-p <pkg>` flags for `cargo build`
ua_discover_extension_bins() {
  wt_dir="$1"
  EXT_BIN_ARTIFACTS=""
  EXT_BIN_PKGS=""
  [ -d "$wt_dir/extensions" ] || return 0
  for ext_dir in "$wt_dir/extensions"/*; do
    [ -d "$ext_dir" ] || continue
    manifest="$ext_dir/Cargo.toml"
    [ -f "$manifest" ] || continue
    pkg=$(awk '
      /^\[package\]/ { in_pkg=1; next }
      /^\[/ { in_pkg=0 }
      in_pkg && /^[[:space:]]*name[[:space:]]*=/ {
        sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; exit
      }
    ' "$manifest")
    [ -n "$pkg" ] || continue
    bins=$(awk '
      /^\[\[bin\]\]/ { in_bin=1; next }
      /^\[/ { in_bin=0 }
      in_bin && /^[[:space:]]*name[[:space:]]*=/ {
        sub(/^[^"]*"/, ""); sub(/".*$/, ""); print
      }
    ' "$manifest")
    if [ -z "$bins" ] && [ -f "$ext_dir/src/main.rs" ]; then
      bins="$pkg"
    fi
    if [ -n "$bins" ]; then
      EXT_BIN_PKGS="$EXT_BIN_PKGS -p $pkg"
      for b in $bins; do
        EXT_BIN_ARTIFACTS="$EXT_BIN_ARTIFACTS $b"
      done
    fi
  done
  EXT_BIN_ARTIFACTS=$(printf '%s' "$EXT_BIN_ARTIFACTS" | sed 's/^ *//')
  EXT_BIN_PKGS=$(printf '%s' "$EXT_BIN_PKGS" | sed 's/^ *//')
}

# Classify changed repo-relative paths into the 5 upgrade buckets.
# Reads INCLUDE_STRATEGIES (0/1) and CLEAN_BUILD (0/1); sets NEED_CORE,
# NEED_WEBUI, NEED_RUST_STRATEGIES, NEED_LUA_STRATEGIES, NEED_SCRIPTS.
# An empty/missing path-list argument fails closed to building all in-scope
# buckets (used for --clean and missing/unreachable baseline SHAs).
ua_plan_from_files() {
  core_files="${1:-}"
  strat_files="${2:-$core_files}"
  inc_strat="${INCLUDE_STRATEGIES:-0}"
  clean="${CLEAN_BUILD:-0}"
  rebuild_webui="${REBUILD_WEBUI:-0}"

  NEED_CORE=0; NEED_WEBUI=0; NEED_RUST_STRATEGIES=0; NEED_LUA_STRATEGIES=0; NEED_SCRIPTS=0
  if [ "$clean" = "1" ]; then
    NEED_CORE=1; NEED_WEBUI=1; NEED_SCRIPTS=1
    [ "$inc_strat" = "1" ] && { NEED_RUST_STRATEGIES=1; NEED_LUA_STRATEGIES=1; }
    return 0
  fi

  if [ -z "$core_files" ] || [ ! -f "$core_files" ]; then
    NEED_CORE=1
    NEED_WEBUI=1
    NEED_SCRIPTS=1
  else
    while IFS= read -r p; do
      [ -n "$p" ] || continue
      case "$p" in
        Cargo.toml|Cargo.lock|core/*|extensions/*|tools/*|ui/ui_kit/*|ui/ui_kit_panel/*|user_layer/strategy_api/*|user_layer/strategy_logic/*|user_layer/parity_logic/*|user_layer/lua_runtime/*)
          NEED_CORE=1
          ;;
        ui/webapp/webui/*)
          NEED_WEBUI=1
          ;;
        scripts/upgrade.sh|scripts/lib/upgrade-artifacts.sh|scripts/lib/upgrade-worktree.sh)
          NEED_SCRIPTS=1
          ;;
      esac
    done < "$core_files"
  fi

  if [ "$inc_strat" = "1" ]; then
    if [ -z "$strat_files" ] || [ ! -f "$strat_files" ]; then
      NEED_RUST_STRATEGIES=1
      NEED_LUA_STRATEGIES=1
    else
      while IFS= read -r p; do
        [ -n "$p" ] || continue
        case "$p" in
          Cargo.toml|Cargo.lock|core/bk_contract/*|core/data_model/*|core/market_api/*|user_layer/strategy_api/*|user_layer/parity_strategy/*|user_layer/strategies/*)
            NEED_RUST_STRATEGIES=1
            ;;
          user_layer/strategies_lua/*)
            NEED_LUA_STRATEGIES=1
            ;;
        esac
      done < "$strat_files"
    fi
  fi

  # Fail closed if any in-scope artifact is missing from the running checkout.
  if [ -n "${REPO_ROOT:-}" ]; then
    if [ "$NEED_CORE" = "0" ]; then
      for f in ${ARTIFACTS:-}; do
        [ -f "$REPO_ROOT/target/release/$f" ] || { NEED_CORE=1; break; }
      done
    fi
    if [ "$NEED_WEBUI" = "0" ] && [ -n "${DIST_DIR:-}" ]; then
      [ -f "$REPO_ROOT/$DIST_DIR/index.html" ] || NEED_WEBUI=1
    fi
    if [ "$NEED_SCRIPTS" = "0" ] && [ -n "${UPGRADE_SCRIPTS:-}" ]; then
      for rel in $UPGRADE_SCRIPTS; do
        [ -f "$REPO_ROOT/$rel" ] || { NEED_SCRIPTS=1; break; }
      done
    fi
    if [ "$inc_strat" = "1" ]; then
      if [ "$NEED_RUST_STRATEGIES" = "0" ] && [ -n "${DYLIB_DIRS:-}" ]; then
        found_dylib=0
        for d in $DYLIB_DIRS; do
          for f in "$REPO_ROOT/$d"/*.dylib "$REPO_ROOT/$d"/*.so; do
            if [ -f "$f" ]; then found_dylib=1; break; fi
          done
          [ "$found_dylib" = "1" ] && break
        done
        [ "$found_dylib" = "1" ] || NEED_RUST_STRATEGIES=1
      fi
      if [ "$NEED_LUA_STRATEGIES" = "0" ] && [ -n "${LUA_STRATEGIES_DIR:-}" ]; then
        [ -d "$REPO_ROOT/$LUA_STRATEGIES_DIR" ] || NEED_LUA_STRATEGIES=1
      fi
    fi
  fi

  if [ "$rebuild_webui" = "1" ]; then
    NEED_WEBUI=1
  fi
}

# Compute the incremental/clean build plan from git history in <wt_dir>.
# Args: <wt_dir> <old_core_sha> <old_strat_sha> <new_sha>
# Sets PLAN_REASON and NEED_* variables.
ua_compute_plan() {
  wt_dir="$1"
  old_core="$2"
  old_strat="$3"
  new_sha="$4"

  if [ "${CLEAN_BUILD:-0}" = "1" ]; then
    PLAN_REASON="clean rebuild requested (--clean)"
    ua_plan_from_files "" ""
    return 0
  fi

  plan_tmp=$(mktemp -d "${TMPDIR:-/tmp}/bk-plan-XXXXXX")
  core_list=""
  strat_list=""
  reasons=""

  if [ -n "$old_core" ] && git -C "$wt_dir" cat-file -e "$old_core^{commit}" 2>/dev/null; then
    core_list="$plan_tmp/core.diff"
    git -C "$wt_dir" diff --name-only "$old_core" "$new_sha" > "$core_list"
    reasons="core diff ${old_core%"${old_core#????????????}"}..${new_sha%"${new_sha#????????????}"}"
  else
    reasons="no reachable deployed-sha baseline (core fail-closed)"
  fi

  if [ "${INCLUDE_STRATEGIES:-0}" = "1" ]; then
    if [ -n "$old_strat" ] && git -C "$wt_dir" cat-file -e "$old_strat^{commit}" 2>/dev/null; then
      strat_list="$plan_tmp/strat.diff"
      git -C "$wt_dir" diff --name-only "$old_strat" "$new_sha" > "$strat_list"
      reasons="$reasons; strategies diff ${old_strat%"${old_strat#????????????}"}..${new_sha%"${new_sha#????????????}"}"
    else
      reasons="$reasons; no reachable deployed-strategies-sha baseline (strategies fail-closed)"
    fi
  fi

  if [ "${REBUILD_WEBUI:-0}" = "1" ]; then
    reasons="$reasons; forced WebUI rebuild (--rebuild-webui)"
  fi
  PLAN_REASON="$reasons"
  ua_plan_from_files "$core_list" "$strat_list"
  rm -rf "$plan_tmp"
}

# Stage everything the release plan carries. Fails loudly when a requested
# bucket produced nothing: "the build produced nothing here" must never be read
# as "nothing to ship".
ua_stage() {
  mkdir -p "$STAGE"

  # Which release profile produced these binaries. The low-mem profile drops fat
  # LTO and raises codegen-units, so its artifacts are not byte-identical to the
  # CI release build; when an upgrade is later blamed for a behaviour change,
  # this file is the difference between "the low-mem build was in force" and a
  # guess. Written before the binaries so a partially staged set is never
  # mistaken for a fully profiled one.
  {
    printf 'profile=%s\n' "${BUILD_PROFILE:-release}"
    printf 'lto=%s\n' "${CARGO_PROFILE_RELEASE_LTO:-fat}"
    printf 'codegen_units=%s\n' "${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-1}"
    printf 'jobs=%s\n' "${CARGO_BUILD_JOBS:-default}"
  } > "$STAGE/build-profile.txt"

  if [ "${NEED_CORE:-1}" = "1" ]; then
    mkdir -p "$STAGE/bin"
    for f in $ARTIFACTS; do
      if [ ! -f "$BUILD_WT/target/release/$f" ]; then
        ua_die "the build produced no $f at $BUILD_WT/target/release/$f"
      fi
      cp "$BUILD_WT/target/release/$f" "$STAGE/bin/$f"
    done
  fi

  : > "$STAGE/dylibs.list"

  # Strategy cdylibs. The kernel scans its approved roots recursively for
  # *.dylib/*.so, so these are code, not build residue: a stale cdylib means the
  # running kernel executes a previous build.
  if [ "${NEED_RUST_STRATEGIES:-1}" = "1" ]; then
    for d in $DYLIB_DIRS; do
      for src in "$BUILD_WT/$d"/*.dylib "$BUILD_WT/$d"/*.so; do
        [ -f "$src" ] || continue
        name=$(basename "$src")
        mkdir -p "$STAGE/dylibs/$d"
        cp "$src" "$STAGE/dylibs/$d/$name"
        printf '%s %s\n' "$d" "$name" >> "$STAGE/dylibs.list"
      done
    done
    [ -s "$STAGE/dylibs.list" ] || ua_die "no strategy cdylib was built under: $DYLIB_DIRS"
  fi

  if [ "${NEED_WEBUI:-1}" = "1" ]; then
    if [ ! -d "$BUILD_WT/$DIST_DIR" ]; then
      ua_die "the panel build produced no $DIST_DIR"
    fi
    mkdir -p "$STAGE/dist"
    cp -a "$BUILD_WT/$DIST_DIR/." "$STAGE/dist/"
  fi

  # Shipped Lua strategy packages (only when included by --full and needed).
  # Staged per-package so install only updates shipped packages and NEVER
  # removes operator-created blueprint packages.
  if [ "${NEED_LUA_STRATEGIES:-1}" = "1" ] && [ -n "${LUA_STRATEGIES_DIR:-}" ] && [ -d "$BUILD_WT/$LUA_STRATEGIES_DIR" ]; then
    : > "$STAGE/lua_strategies.list"
    mkdir -p "$STAGE/lua_strategies"
    for pkg_dir in "$BUILD_WT/$LUA_STRATEGIES_DIR"/*; do
      [ -d "$pkg_dir" ] || continue
      pkg=$(basename "$pkg_dir")
      cp -a "$pkg_dir" "$STAGE/lua_strategies/$pkg"
      printf '%s\n' "$pkg" >> "$STAGE/lua_strategies.list"
    done
  fi

  # Propagate upgrade scripts whenever they changed (or in --clean mode) so
  # future `blitzkrieg upgrade` runs execute the updated scripts.
  if [ "${NEED_SCRIPTS:-0}" = "1" ] && [ -n "${UPGRADE_SCRIPTS:-}" ]; then
    : > "$STAGE/scripts.list"
    for rel in $UPGRADE_SCRIPTS; do
      [ -f "$BUILD_WT/$rel" ] || ua_die "missing upgrade script $rel in $BUILD_WT"
      mkdir -p "$STAGE/scripts/$(dirname "$rel")"
      cp -a "$BUILD_WT/$rel" "$STAGE/scripts/$rel"
      printf '%s\n' "$rel" >> "$STAGE/scripts.list"
    done
  fi

}

# What the running checkout would gain — printed for both `--check` and a real
# upgrade, because "the deploy is green" and "the deploy changed something" are
# different questions and only the second one explains behaviour that did not move.
ua_drift() {

  if [ -d "$STAGE/bin" ]; then
    printf '  core binaries:\n'
    for f in $ARTIFACTS; do
      [ -f "$STAGE/bin/$f" ] || continue
      live="$REPO_ROOT/target/release/$f"
      if [ ! -f "$live" ]; then
        printf '    + %s (new)\n' "$f"
      elif cmp -s "$STAGE/bin/$f" "$live"; then
        printf '    = %s\n' "$f"
      else
        printf '    ~ %s (updated)\n' "$f"
      fi
    done
  fi

  if [ -s "$STAGE/dylibs.list" ]; then
    printf '  strategy cdylibs:\n'
    while read -r d name; do
      live="$REPO_ROOT/$d/$name"
      if [ ! -f "$live" ]; then
        printf '    + %s (new)\n' "$name"
      elif cmp -s "$STAGE/dylibs/$d/$name" "$live"; then
        printf '    = %s\n' "$name"
      else
        printf '    ~ %s (rebuilt — the kernel has been running the previous build)\n' "$name"
      fi
    done < "$STAGE/dylibs.list"
  fi

  if [ -d "$STAGE/dist" ]; then
    printf '  %s:\n' "$DIST_DIR"
    if [ ! -d "$REPO_ROOT/$DIST_DIR" ]; then
      printf '    + the running checkout has no bundle\n'
    elif cmp -s "$STAGE/dist/index.html" "$REPO_ROOT/$DIST_DIR/index.html"; then
      printf '    = the bundle matches\n'
    else
      printf '    ~ the bundle differs from the running one\n'
    fi
  fi

  if [ -s "$STAGE/lua_strategies.list" ]; then
    printf '  %s:\n' "$LUA_STRATEGIES_DIR"
    while read -r pkg; do
      [ -n "$pkg" ] || continue
      live_pkg="$REPO_ROOT/$LUA_STRATEGIES_DIR/$pkg"
      if [ ! -d "$live_pkg" ]; then
        printf '    + %s (new)\n' "$pkg"
      elif diff -rq "$STAGE/lua_strategies/$pkg" "$live_pkg" >/dev/null 2>&1; then
        printf '    = %s\n' "$pkg"
      else
        printf '    ~ %s (updated — the kernel has been running the previous Lua package)\n' "$pkg"
      fi
    done < "$STAGE/lua_strategies.list"
  fi

  if [ -s "$STAGE/scripts.list" ]; then
    printf '  upgrade scripts:\n'
    while read -r rel; do
      [ -n "$rel" ] || continue
      live="$REPO_ROOT/$rel"
      if [ ! -f "$live" ]; then
        printf '    + %s (new)\n' "$rel"
      elif cmp -s "$STAGE/scripts/$rel" "$live"; then
        printf '    = %s\n' "$rel"
      else
        printf '    ~ %s (updated)\n' "$rel"
      fi
    done < "$STAGE/scripts.list"
  fi
}

# `rm -rf` is the one irreversible step in here, so it never sees a bare variable:
# the path must be inside the checkout it belongs to, or the caller hears about it.
ua_rm_tree() {
  case "$1" in
    "$REPO_ROOT"/?*) rm -rf "$1" ;;
    *) ua_die "refusing to remove '$1': not inside $REPO_ROOT" ;;
  esac
}

# Install the staged set, keeping every replaced file under ROLLBACK first.
# Callers stop the stack before this and verify after it.
ua_install() {
  mkdir -p "$ROLLBACK"
  # Files the running checkout did NOT have before this install. Rollback restores
  # what it replaced; these are the ones it has to take away again, and recording
  # them here is what keeps that list exact instead of guessed.
  : > "$ROLLBACK/added.list"

  if [ -d "$STAGE/bin" ]; then
    mkdir -p "$ROLLBACK/bin" "$REPO_ROOT/target/release"
    for f in $ARTIFACTS; do
      [ -f "$STAGE/bin/$f" ] || continue
      if [ -f "$REPO_ROOT/target/release/$f" ]; then
        cp -a "$REPO_ROOT/target/release/$f" "$ROLLBACK/bin/$f"
      else
        printf '%s\n' "target/release/$f" >> "$ROLLBACK/added.list"
      fi
      cp "$STAGE/bin/$f" "$REPO_ROOT/target/release/$f.new"
      mv "$REPO_ROOT/target/release/$f.new" "$REPO_ROOT/target/release/$f"
    done
  fi

  if [ -s "$STAGE/dylibs.list" ]; then
    mkdir -p "$ROLLBACK/dylibs"
    while read -r d name; do
      live="$REPO_ROOT/$d/$name"
      if [ -f "$live" ]; then
        cp -a "$live" "$ROLLBACK/dylibs/$name"
      else
        printf '%s\n' "$d/$name" >> "$ROLLBACK/added.list"
      fi
      mkdir -p "$REPO_ROOT/$d"
      cp "$STAGE/dylibs/$d/$name" "$live.new"
      mv "$live.new" "$live"
    done < "$STAGE/dylibs.list"
  fi

  if [ -d "$STAGE/dist" ]; then
    if [ -d "$REPO_ROOT/$DIST_DIR" ]; then
      cp -a "$REPO_ROOT/$DIST_DIR" "$ROLLBACK/dist"
    fi
    ua_rm_tree "$REPO_ROOT/$DIST_DIR"
    mkdir -p "$REPO_ROOT/$DIST_DIR"
    cp -a "$STAGE/dist/." "$REPO_ROOT/$DIST_DIR/"
  fi

  # Overlay shipped Lua strategy packages only (operator-created packages stay untouched).
  if [ -s "$STAGE/lua_strategies.list" ]; then
    mkdir -p "$REPO_ROOT/$LUA_STRATEGIES_DIR" "$ROLLBACK/lua_strategies"
    while read -r pkg; do
      [ -n "$pkg" ] || continue
      live_pkg="$REPO_ROOT/$LUA_STRATEGIES_DIR/$pkg"
      if [ -d "$live_pkg" ]; then
        cp -a "$live_pkg" "$ROLLBACK/lua_strategies/$pkg"
        ua_rm_tree "$live_pkg"
      else
        printf '%s\n' "$LUA_STRATEGIES_DIR/$pkg" >> "$ROLLBACK/added.list"
      fi
      cp -a "$STAGE/lua_strategies/$pkg" "$live_pkg"
    done < "$STAGE/lua_strategies.list"
  fi

  if [ -s "$STAGE/scripts.list" ]; then
    while read -r rel; do
      [ -n "$rel" ] || continue
      live="$REPO_ROOT/$rel"
      mkdir -p "$(dirname "$live")"
      if [ -f "$live" ]; then
        mkdir -p "$ROLLBACK/scripts/$(dirname "$rel")"
        cp -a "$live" "$ROLLBACK/scripts/$rel"
      else
        printf '%s\n' "$rel" >> "$ROLLBACK/added.list"
      fi
      cp -a "$STAGE/scripts/$rel" "$live.new"
      mv "$live.new" "$live"
    done < "$STAGE/scripts.list"
  fi

}

# Byte-for-byte comparison of what landed against what was staged. A `cp` that
# ran out of disk is the failure this catches, and it must be caught BEFORE the
# stack is restarted on the half-written set.
ua_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    ua_die "neither sha256sum nor shasum is installed"
  fi
}

ua_verify() {
  if [ -d "$STAGE/bin" ]; then
    for f in $ARTIFACTS; do
      [ -f "$STAGE/bin/$f" ] || continue
      want=$(ua_sha256 "$STAGE/bin/$f")
      got=$(ua_sha256 "$REPO_ROOT/target/release/$f")
      [ "$want" = "$got" ] || ua_die "$f did not land intact in target/release"
    done
  fi

  if [ -s "$STAGE/dylibs.list" ]; then
    while read -r d name; do
      cmp -s "$STAGE/dylibs/$d/$name" "$REPO_ROOT/$d/$name" ||
        ua_die "$d/$name did not land intact"
    done < "$STAGE/dylibs.list"
  fi

  if [ -d "$STAGE/dist" ]; then
    cmp -s "$STAGE/dist/index.html" "$REPO_ROOT/$DIST_DIR/index.html" ||
      ua_die "the panel bundle did not land intact"
  fi

  if [ -s "$STAGE/lua_strategies.list" ]; then
    while read -r pkg; do
      [ -n "$pkg" ] || continue
      diff -rq "$STAGE/lua_strategies/$pkg" "$REPO_ROOT/$LUA_STRATEGIES_DIR/$pkg" >/dev/null 2>&1 ||
        ua_die "lua strategy package $pkg did not land intact"
    done < "$STAGE/lua_strategies.list"
  fi

  if [ -s "$STAGE/scripts.list" ]; then
    while read -r rel; do
      [ -n "$rel" ] || continue
      cmp -s "$STAGE/scripts/$rel" "$REPO_ROOT/$rel" ||
        ua_die "upgrade script $rel did not land intact"
    done < "$STAGE/scripts.list"
  fi

}

# Put the previous set back. Used only by the failure path of a real upgrade, so
# it must work with whatever part of ROLLBACK exists (a first install has no
# previous config, say) rather than assuming a complete set.
ua_rollback() {
  for f in $ARTIFACTS; do
    if [ -f "$ROLLBACK/bin/$f" ]; then
      cp -a "$ROLLBACK/bin/$f" "$REPO_ROOT/target/release/$f"
    fi
  done

  if [ -f "$STAGE/dylibs.list" ]; then
    while read -r d name; do
      if [ -f "$ROLLBACK/dylibs/$name" ]; then
        cp -a "$ROLLBACK/dylibs/$name" "$REPO_ROOT/$d/$name"
      fi
    done < "$STAGE/dylibs.list"
  fi

  if [ -d "$ROLLBACK/dist" ]; then
    ua_rm_tree "$REPO_ROOT/$DIST_DIR"
    cp -a "$ROLLBACK/dist" "$REPO_ROOT/$DIST_DIR"
  fi

  if [ -d "$ROLLBACK/lua_strategies" ]; then
    for rb_pkg in "$ROLLBACK/lua_strategies"/*; do
      [ -d "$rb_pkg" ] || continue
      pkg=$(basename "$rb_pkg")
      ua_rm_tree "$REPO_ROOT/$LUA_STRATEGIES_DIR/$pkg"
      cp -a "$rb_pkg" "$REPO_ROOT/$LUA_STRATEGIES_DIR/$pkg"
    done
  fi

  if [ -s "$STAGE/scripts.list" ]; then
    while read -r rel; do
      [ -n "$rel" ] || continue
      if [ -f "$ROLLBACK/scripts/$rel" ]; then
        cp -a "$ROLLBACK/scripts/$rel" "$REPO_ROOT/$rel"
      fi
    done < "$STAGE/scripts.list"
  fi

  # Last, so it also covers a cdylib/package/script the install added: the
  # previous state did not contain these, and a rollback that leaves them behind
  # is not a rollback.
  if [ -f "$ROLLBACK/added.list" ]; then
    while read -r rel; do
      if [ -n "$rel" ]; then
        ua_rm_tree "$REPO_ROOT/$rel"
      fi
    done < "$ROLLBACK/added.list"
  fi
}

# Keep the three newest target/<prefix>-* directories (rollbacks and stages).
ua_prune_dirs() {
  prefix="$1"
  ls -1dt "$REPO_ROOT/target/${prefix}"-* 2>/dev/null | tail -n +4 | while read -r old; do
    case "$old" in
      "$REPO_ROOT/target/${prefix}"-*) ua_rm_tree "$old" ;;
      *) ua_die "refusing to prune '$old': not a $prefix directory" ;;
    esac
  done
}

ua_prune_rollbacks() { ua_prune_dirs rollback; }
ua_prune_stages()    { ua_prune_dirs upgrade-stage; }

# ── the post-start panel probe (#688) ────────────────────────────────────────
# Three helpers, each pure enough for the propagate test to drive with no
# network and no live stack.

# The address the panel actually listens on, following the same precedence the
# launcher resolves at startup (`blitzkrieg run`, see run_unified):
#   $1 = --addr if given   >   BLITZKRIEG_PANEL_ADDR (the repo .env carries it)
#   >   127.0.0.1:51888 (loopback default)
# The old probe hardcoded the loopback default. This production server binds
# 0.0.0.0:<port> via .env, so the probe shot a host:port that answers —
# verified 2026-10-28 — yet every upgrade logged `panel probe 000000`.
ua_panel_addr() {
  addr_env=""
  if [ -f "$REPO_ROOT/.env" ]; then
    # Last assignment wins: parse_env_file/set_var semantics in env_file.rs.
    addr_env=$(sed -n 's/^[[:space:]]*BLITZKRIEG_PANEL_ADDR=[[:space:]]*//p' "$REPO_ROOT/.env" | tail -n 1)
    # One optional layer of matching quotes, as the .env parser strips.
    case "$addr_env" in
      \"*\") addr_env=${addr_env#\"}; addr_env=${addr_env%\"} ;;
      \'*\') addr_env=${addr_env#\'}; addr_env=${addr_env%\'} ;;
    esac
  fi
  if [ -n "$1" ]; then
    printf '%s\n' "$1"
  elif [ -n "$addr_env" ]; then
    printf '%s\n' "$addr_env"
  else
    printf '127.0.0.1:51888\n'
  fi
}

# Normalize a listen addr to a probe URL. A wildcard 0.0.0.0 host is replaced
# with 127.0.0.1 (`curl http://0.0.0.0:51888/` fails on macOS).
ua_probe_url() {
  host="${1%%:*}"
  port="${1#*:}"
  [ "$host" = "0.0.0.0" ] && host="127.0.0.1"
  printf 'http://%s:%s/panel/\n' "$host" "$port"
}

# The probe itself: `$1` = full URL, `$2` = attempts, `$3` = per-attempt curl
# timeout in seconds. Retries, because the launcher spawns the core and the web
# thread concurrently — after .core-lock carries the new identity the bind can
# still be microseconds away. Prints the final HTTP code (000 = could not
# connect; curl already said it once, so no `|| echo` doubling).
ua_panel_probe() {
  url="$1"; attempts="$2"; timeout="$3"
  code=000
  n=0
  while [ "$n" -lt "$attempts" ]; do
    # `|| true` keeps the failure status off the assignment: under the caller's
    # `set -e` a connection refusal (curl exit 7) would otherwise abort the
    # function before the final printf, and the probe would report NOTHING.
    code=$(curl -4 -s -o /dev/null -w '%{http_code}' --connect-timeout "$timeout" "$url" 2>/dev/null || true)
    [ -n "$code" ] || code=000
    n=$((n + 1))
    [ "$code" = "000" ] || break
    [ "$n" -lt "$attempts" ] && sleep 2
  done
  printf '%s\n' "$code"
}

# Is the webui's node_modules behind its lockfile? A pure file-mtime verdict —
# this library still knows nothing about npm. The bare `[ -d node_modules ]`
# this replaces skipped the install forever after the first one, so a dependency
# ADDED to package.json never landed and the build died on the import
# (2026-10-06: Rollup could not resolve @vue-flow/core).
#   * no node_modules                  -> stale (nothing installed yet)
#   * package-lock.json NEWER than it  -> stale (deps changed since the install;
#                                         npm ci recreates the tree, so a fresh
#                                         install always carries the newer mtime,
#                                         and a checkout/merge that updates the
#                                         lockfile is exactly the signal wanted)
#   * anything else (no lockfile ...)  -> NOT stale: the build itself fails loudly
#                                         on a broken tree, and that error is the
#                                         right one — this verdict exists only to
#                                         catch the silent-skip case.
# Returns 0 = stale, 1 = fresh. $1 = the webui root.
ua_node_modules_stale() {
  webui="$1"
  [ -d "$webui/node_modules" ] || return 0
  [ -f "$webui/package-lock.json" ] && [ "$webui/package-lock.json" -nt "$webui/node_modules" ] && return 0
  return 1
}

# Effective memory ceiling in MiB (0 if undetectable). Optional $1 overrides
# detection for offline tests.
#
# cgroup FIRST, then /proc/meminfo. Inside a container the latter reports the
# HOST's RAM, so a 1 GB container on a 64 GB host looked comfortable, skipped
# the low-mem profile, and died at link time — the exact failure this function
# exists to prevent. cgroup v2 names the real ceiling in `memory.max`; v1 uses
# `memory.limit_in_bytes`, which reports a ~2^63 sentinel for "unlimited".
ua_host_mem_mb() {
  if [ -n "${1:-}" ]; then
    printf '%s\n' "$1"
    return 0
  fi
  if [ -r /sys/fs/cgroup/memory.max ]; then
    limit=$(cat /sys/fs/cgroup/memory.max 2>/dev/null || true)
    case "$limit" in
      ''|max|*[!0-9]*) ;;
      *)
        if [ "$limit" -gt 0 ]; then
          printf '%d\n' "$((limit / 1048576))"
          return 0
        fi
        ;;
    esac
  fi
  if [ -r /sys/fs/cgroup/memory/memory.limit_in_bytes ]; then
    limit=$(cat /sys/fs/cgroup/memory/memory.limit_in_bytes 2>/dev/null || true)
    case "$limit" in
      ''|*[!0-9]*) ;;
      *)
        # 13+ digits is the unlimited sentinel, not a real ceiling.
        if [ "${#limit}" -le 12 ] && [ "$limit" -gt 0 ]; then
          printf '%d\n' "$((limit / 1048576))"
          return 0
        fi
        ;;
    esac
  fi
  if [ -r /proc/meminfo ]; then
    awk '/^MemTotal:/ { printf "%d\n", int($2 / 1024); exit }' /proc/meminfo
    return 0
  fi
  if command -v sysctl >/dev/null 2>&1; then
    bytes=$(sysctl -n hw.memsize 2>/dev/null || true)
    if [ -n "$bytes" ]; then
      awk -v b="$bytes" 'BEGIN { printf "%d\n", int(b / 1048576) }'
      return 0
    fi
  fi
  printf '0\n'
}

# Swap ceiling in MiB (0 on non-Linux or when undetectable). cgroup v2 tracks
# swap separately in `memory.swap.max`; a container limited there does not get
# the host's swap either.
ua_host_swap_mb() {
  if [ -r /sys/fs/cgroup/memory.swap.max ]; then
    limit=$(cat /sys/fs/cgroup/memory.swap.max 2>/dev/null || true)
    case "$limit" in
      ''|max|*[!0-9]*) ;;
      *)
        if [ "$limit" -gt 0 ]; then
          printf '%d\n' "$((limit / 1048576))"
          return 0
        fi
        ;;
    esac
  fi
  if [ -r /proc/meminfo ]; then
    awk '/^SwapTotal:/ { printf "%d\n", int($2 / 1024); exit }' /proc/meminfo
    return 0
  fi
  printf '0\n'
}

# Verdict on whether a low-mem release build can actually finish on this host.
# Args: <ram_mb> <swap_mb>. Echoes "<ram>MB RAM + <swap>MB swap = <total>MB".
#
# Returns 0 = fine, 1 = will finish but Swap-backed and slow, 2 = the OOM killer
# wins. Thresholds come from the low-mem profile's own footprint (lto=off,
# codegen-units=16, jobs=1): one rustc plus the linker peaks around 0.8-1.5 GB,
# and a host with less than ~1.5 GB of RAM+swap dies mid-link with exit 137
# AFTER paying for the whole dependency graph. Refusing up front with the exact
# remedy is cheaper than an hour of silence followed by a kill.
ua_build_mem_verdict() {
  ram_mb="${1:-0}"
  swap_mb="${2:-0}"
  case "$ram_mb" in ''|*[!0-9]*) ram_mb=0 ;; esac
  case "$swap_mb" in ''|*[!0-9]*) swap_mb=0 ;; esac
  total_mb=$((ram_mb + swap_mb))
  printf '%sMB RAM + %sMB swap = %sMB\n' "$ram_mb" "$swap_mb" "$total_mb"
  if [ "$total_mb" -lt 1536 ]; then
    return 2
  fi
  if [ "$total_mb" -lt 2560 ]; then
    return 1
  fi
  return 0
}

# Decide whether low-memory build overrides should be enabled.
# Args: <mode: auto|1|on|0|off> <mem_mb>
# Returns 0 = enable low-mem build, 1 = keep default fat-LTO release profile.
ua_low_mem_decide() {
  mode="${1:-auto}"
  mem_mb="${2:-0}"
  case "$mode" in
    1|on|true|yes) return 0 ;;
    0|off|false|no) return 1 ;;
    auto)
      case "$mem_mb" in
        ''|*[!0-9]*) return 1 ;;
      esac
      [ "$mem_mb" -gt 0 ] && [ "$mem_mb" -le 4096 ] && return 0
      return 1
      ;;
    *) ua_die "unknown BLITZKRIEG_UPGRADE_LOW_MEM: $mode (expected: auto, 1, 0)" ;;
  esac
}
