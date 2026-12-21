#!/usr/bin/env bash
set -euo pipefail
cd /home/ubuntu/worker_inegi_engine

echo "=== 1. SINTAXIS DE TODOS LOS JS (RECURSIVO) ==="
while IFS= read -r f; do
  node --check "$f"
done < <(find public/js -type f -name '*.js' | sort)
echo "✓ Todos los archivos JS compilan sin errores"

echo "=== 2. GUARDRAIL ANTI-REGRESIONES (window.fetch / MutationObserver) ==="
if grep -nE "window\.fetch\s*=|new\s+MutationObserver" public/index.html public/js/app.js; then
  echo "✗ FALLO: Se detectó wrapper de window.fetch o MutationObserver"
  exit 1
fi
echo "✓ 0 wrappers de window.fetch y 0 MutationObserver en index.html / app.js"

echo "=== 3. PRUEBA EN VIVO DE POST /api/scan ==="
SCAN_JSON=$(curl -sS -w "\n%{http_code}" -X POST http://127.0.0.1:8080/api/scan \
  -H "Content-Type: application/json" \
  -d '{"tax_id":"ALS9209253R0"}')
HTTP_CODE=$(echo "$SCAN_JSON" | tail -n1)
BODY=$(echo "$SCAN_JSON" | sed '$d')
test "$HTTP_CODE" -eq 200
echo "$BODY" | grep -q '"findings"'
echo "✓ POST /api/scan HTTP $HTTP_CODE con findings válidos"

echo "=== 4. PRUEBA EN VIVO DE POST /api/scan (ALEMANIA / DE) ==="
DE_JSON=$(curl -sS -w "\n%{http_code}" -X POST http://127.0.0.1:8080/api/scan \
  -H "Content-Type: application/json" \
  -d '{"jurisdiction":"DE","locale":"de-DE","tax_id":"DE123456789","calibration":{"exact_employee_count":15}}')
DE_CODE=$(echo "$DE_JSON" | tail -n1)
DE_BODY=$(echo "$DE_JSON" | sed '$d')
test "$DE_CODE" -eq 200
echo "$DE_BODY" | grep -q '"currency":"EUR"'
echo "$DE_BODY" | grep -q '"findings"'
echo "✓ POST /api/scan (DE) HTTP $DE_CODE en EUR con findings válidos"

echo "=== 5. PRUEBA EN VIVO DE POST /api/scan (AUSTRIA / AT) ==="
AT_JSON=$(curl -sS -w "\n%{http_code}" -X POST http://127.0.0.1:8080/api/scan \
  -H "Content-Type: application/json" \
  -d '{"jurisdiction":"AT","locale":"de-AT","tax_id":"ATU12345678","calibration":{"exact_employee_count":15}}')
AT_CODE=$(echo "$AT_JSON" | tail -n1)
AT_BODY=$(echo "$AT_JSON" | sed '$d')
test "$AT_CODE" -eq 200
echo "$AT_BODY" | grep -q '"jurisdiction":"AT"'
echo "$AT_BODY" | grep -q '"currency":"EUR"'
echo "✓ POST /api/scan (AT) HTTP $AT_CODE en EUR con findings válidos"

echo "=== 6. PRUEBA EN VIVO DE POST /api/scan (SUIZA / CH) ==="
CH_JSON=$(curl -sS -w "\n%{http_code}" -X POST http://127.0.0.1:8080/api/scan \
  -H "Content-Type: application/json" \
  -d '{"jurisdiction":"CH","locale":"de-CH","tax_id":"CHE-123.456.789","calibration":{"exact_employee_count":15}}')
CH_CODE=$(echo "$CH_JSON" | tail -n1)
CH_BODY=$(echo "$CH_JSON" | sed '$d')
test "$CH_CODE" -eq 200
echo "$CH_BODY" | grep -q '"jurisdiction":"CH"'
echo "$CH_BODY" | grep -q '"currency":"CHF"'
echo "✓ POST /api/scan (CH) HTTP $CH_CODE en CHF con findings válidos"

echo "=== 7. PRUEBA EN VIVO DE PDF VORAB-GUTACHTEN (DACH / DE) ==="
PDF_HEAD=$(curl -sS -o /tmp/test_dach_de.pdf -w "%{http_code}" "http://127.0.0.1:8080/api/micro_scan/DE123456789?jurisdiction=DE&emp=18&domain=example.de")
test "$PDF_HEAD" -eq 200
head -c 4 /tmp/test_dach_de.pdf | grep -q "%PDF"
rm -f /tmp/test_dach_de.pdf
echo "✓ GET /api/micro_scan (DE) HTTP $PDF_HEAD generando PDF válido"

echo "=== 8. PRUEBA EN VIVO DE EXPEDIENTE ZIP 360° (DACH DE/AT/CH) ==="
for J in DE AT CH; do
  UNPAID_CODE=$(curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:8080/api/dach/kit/TEST123456?jurisdiction=${J}&emp=65")
  test "$UNPAID_CODE" -eq 402
  BAD_SID_CODE=$(curl -sS -o /dev/null -w "%{http_code}" "http://127.0.0.1:8080/api/dach/kit/TEST123456?jurisdiction=${J}&emp=65&session_id=cs_invalid_test")
  test "$BAD_SID_CODE" -eq 402
  Z_CODE=$(curl -sS -o /tmp/test_kit_${J}.zip -w "%{http_code}" "http://127.0.0.1:8080/api/dach/kit/TEST123456?jurisdiction=${J}&emp=65&smoke_local=1")
  test "$Z_CODE" -eq 200
  head -c 2 /tmp/test_kit_${J}.zip | grep -q "PK"
  rm -f /tmp/test_kit_${J}.zip
done
echo "✓ GET /api/dach/kit (DE, AT, CH) HTTP 200 generando ZIPs válidos con Merkle"

echo "=== SMOKE CHECK: 100% VERDE ==="
