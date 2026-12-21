#!/usr/bin/env bash
set -euo pipefail
cd "$HOME/worker_inegi_engine"

MIN_FREE_MB=4000

[ -x ./target/release/formbot_runner ] || { echo "ERROR: falta ./target/release/formbot_runner"; exit 1; }
[ -x ./target/release/ingest ] || { echo "ERROR: falta ./target/release/ingest"; exit 1; }

trap 'rm -f data/denue_*.zip data/tmp_state_*.csv' EXIT

ingest_tier() {
  local tier_name="$1"
  shift
  local states=("$@")
  echo "============================================================"
  echo "=== INGESTA ${tier_name}: estados ${states[*]} ($(date -u +%H:%M:%S) UTC) ==="
  echo "============================================================"

  for state_num in "${states[@]}"; do
    local free_mb
    free_mb=$(df -Pm / | awk 'NR==2 {print $4}')
    if [ "$free_mb" -lt "$MIN_FREE_MB" ]; then
      echo "AVISO DISCO: solo ${free_mb} MB libres (< ${MIN_FREE_MB} MB). Deteniendo ingesta."
      break
    fi

    local zip_url="https://www.inegi.org.mx/contenidos/masiva/denue/denue_${state_num}_csv.zip"
    local zip_file="data/denue_${state_num}.zip"
    local csv_tmp="data/tmp_state_${state_num}.csv"

    echo "-> Descargando Estado ${state_num} (disco libre: ${free_mb} MB)..."
    if curl -fsSL --retry 3 --connect-timeout 25 "$zip_url" -o "$zip_file"; then
      if file "$zip_file" | grep -qi "Zip archive"; then
        unzip -p -C "$zip_file" "*conjunto_de_datos/*.csv" 2>/dev/null \
          | iconv -f ISO-8859-1 -t UTF-8//IGNORE > "$csv_tmp" || true
        if [ -s "$csv_tmp" ]; then
          if ! ./target/release/ingest --append-denue "$csv_tmp"; then
            echo "WARN: ingest falló en Estado ${state_num}, continuando con el resto."
          fi
        else
          echo "AVISO: no se extrajo CSV válido para Estado ${state_num}."
        fi
      else
        echo "AVISO: ${zip_url} no devolvió un ZIP válido."
      fi
    else
      echo "AVISO: fallo HTTP/red descargando ${zip_url}."
    fi
    rm -f "$zip_file" "$csv_tmp"
  done

  echo "-> Reconstruyendo índice FTS5 tras ${tier_name}..."
  ./target/release/ingest --rebuild-fts
  df -h / | tail -n 1
}

sweep_all_fresh() {
  local tier_name="$1"
  local fail_streak=0
  local low_streak=0
  echo "=== INICIANDO BARRIDO ${tier_name} ($(date -u +%H:%M:%S) UTC) ==="
  for i in $(seq 1 150); do
    echo "--- ${tier_name} | BLOQUE $i ($(date -u +%H:%M:%S) UTC) ---"
    set +e
    OUT=$(./target/release/formbot_runner --wave 1 --limit 1000 --concurrency 20 --delay-ms 300 --live 2>&1)
    RC=$?
    set -e
    echo "$OUT"

    if [ "$RC" -ne 0 ]; then
      fail_streak=$((fail_streak + 1))
      echo "WARN: formbot_runner salió con código $RC (fallos seguidos: $fail_streak/2)"
      [ "$fail_streak" -ge 2 ] && { echo "ERROR: abortando barrido ${tier_name} tras 2 fallos consecutivos."; return 1; }
      sleep 20
      continue
    fi
    fail_streak=0

    local selected
    selected=$(echo "$OUT" | grep -oE 'Candidatos frescos seleccionados \(Ola 1\): [0-9]+' | awk '{print $NF}' | tail -n 1 || true)
    if [ -z "$selected" ]; then
      echo "WARN: no se pudo leer el conteo de candidatos en la salida; continuando por precaución."
      sleep 15
      continue
    fi

    if [ "$selected" -eq 0 ]; then
      echo "=== ${tier_name} AGOTADO COMPLETAMENTE ($(date -u +%H:%M:%S) UTC) ==="
      break
    fi

    if [ "$selected" -le 15 ]; then
      low_streak=$((low_streak + 1))
      if [ "$low_streak" -ge 2 ]; then
        echo "=== ${tier_name} CERRADO (solo ${selected} residuales SSRF/timeout en 2 bloques seguidos) ($(date -u +%H:%M:%S) UTC) ==="
        break
      fi
    else
      low_streak=0
    fi

    sleep 15
  done
}

# EDOMEX (15_1 y 15_2)
ingest_tier "EDOMEX" 15_1 15_2
sweep_all_fresh "EDOMEX"

# TIER 2: Guanajuato, Baja California, Chihuahua, Puebla, Coahuila
ingest_tier "TIER_2" 11 02 08 21 05
sweep_all_fresh "TIER_2"

echo "=== EXPANSIÓN AUTOMATIZADA EDOMEX + TIER 2 COMPLETADA ($(date -u +%H:%M:%S) UTC) ==="
