#!/usr/bin/env python3
"""Checks that need no compiler: versions agree, the SDK pin matches the CI build, JSON files
parse, every language has the same keys, and the README names this version and its files."""
import json, pathlib, re, sys, tomllib

root = pathlib.Path(__file__).resolve().parents[2]
errors = []

cargo = tomllib.loads((root / "Cargo.toml").read_text())
manifest = tomllib.loads((root / "horizon-mod.toml").read_text())
version = cargo["package"]["version"]
if manifest.get("version") != version:
    errors.append(f"Cargo.toml dice {version} pero horizon-mod.toml dice {manifest.get('version')}")
if "wasm" in manifest:
    errors.append("horizon-mod.toml tiene una sección [wasm]: el mod se compila desde el código en CI")

lock = (root / "Cargo.lock").read_text()
m = re.search(r'name = "mod-musica"\nversion = "([^"]+)"', lock)
if not m or m.group(1) != version:
    errors.append(f"Cargo.lock no tiene la versión {version} del mod")

sdk = cargo["package"]["metadata"]["horizon"]["sdk"]
builds = json.loads((root / ".github" / "horizon-builds.json").read_text())["builds"]
if not any(b.get("mode") == "sdk" and b.get("horizon_commit") == sdk for b in builds):
    errors.append(f"Ningún build en modo sdk de .github/horizon-builds.json usa el SDK {sdk} de Cargo.toml")

readme = (root / "README.md").read_text(encoding="utf-8")
if f"versión {version}" not in readme:
    errors.append(f"El README no tiene changelog para la {version}")
if f"Horizon-{version}-" not in readme:
    errors.append(f"La insignia de versión del README no dice {version}")
for zip_name in sorted(set(re.findall(r"MiMusica-[0-9.]+\.zip", readme))):
    if not (root / zip_name).exists():
        errors.append(f"El README enlaza {zip_name}, que no está en el repositorio")

for key in ("id", "name", "api", "side", "license"):
    if not manifest.get(key):
        errors.append(f"horizon-mod.toml no tiene '{key}'")

for p in (root / "assets").rglob("*.json"):
    try:
        json.loads(p.read_text(encoding="utf-8"))
    except Exception as e:
        errors.append(f"JSON inválido: {p.relative_to(root)}: {e}")

langs = {p.stem: json.loads(p.read_text(encoding="utf-8")) for p in (root / "assets").rglob("lang/*.json")}
if "en_us" in langs:
    for name, table in langs.items():
        missing = set(langs["en_us"]) - set(table)
        extra = set(table) - set(langs["en_us"])
        if missing:
            errors.append(f"{name} no traduce {len(missing)} claves de en_us (p. ej. {sorted(missing)[:3]})")
        if extra:
            errors.append(f"{name} tiene {len(extra)} claves que en_us no tiene (p. ej. {sorted(extra)[:3]})")

tag = sys.argv[1] if len(sys.argv) > 1 else ""
if tag.startswith("v") and tag[1:] != version:
    errors.append(f"El tag {tag} no coincide con la versión {version}")

if errors:
    for e in errors:
        print(f"::error::{e}")
    sys.exit(1)
print(f"OK: versión {version}, SDK {sdk[:7]}, JSON, idiomas y changelog en orden")
