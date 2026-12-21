#!/usr/bin/env python3
import argparse, re, secrets, sqlite3, sys, time
from pathlib import Path

DB_PATH = Path(__file__).resolve().parent.parent / "data" / "mallen_prod.db"

p = argparse.ArgumentParser(description="Genera una API Key piloto para Mallen Core")
p.add_argument("despacho", help="Nombre comercial del despacho")
p.add_argument("email", help="Correo del contacto")
p.add_argument("--creditos", type=int, default=3, help="Créditos iniciales (default: 3)")
p.add_argument("--dias", type=int, default=30, help="Vigencia en días (default: 30)")
p.add_argument("--vendedor", default="PILOTO_DIRECTO", help="Código de atribución [A-Z0-9_-] (min 2 chars)")
args = p.parse_args()

if args.creditos <= 0:
    sys.exit("Error: --creditos debe ser mayor a 0")
if args.dias <= 0:
    sys.exit("Error: --dias debe ser mayor a 0")

vendedor = re.sub(r"[^A-Z0-9_-]", "", args.vendedor.strip().upper())[:32]
if len(vendedor) < 2:
    vendedor = "PILOTO_DIRECTO"

despacho = args.despacho.strip()
email = args.email.strip().lower()
if not despacho or "@" not in email:
    sys.exit("Error: despacho y correo válido son requeridos")

api_key = "MALLEN-PILOT-" + secrets.token_hex(12).upper()
expires_at = int(time.time()) + (args.dias * 86400)

con = sqlite3.connect(str(DB_PATH), timeout=10)
con.execute(
    """
    INSERT INTO agency_accounts
      (api_key, partner_name, email, plan, credits_remaining, trial_expires_at, active, sales_rep)
    VALUES (?1, ?2, ?3, 'piloto_cortesia', ?4, ?5, 1, ?6)
    """,
    (api_key, despacho, email, args.creditos, expires_at, vendedor),
)
con.commit()
con.close()

print(f"✓ Llave piloto creada para: {despacho}")
print(f"  API Key  : {api_key}")
print(f"  Créditos : {args.creditos}")
print(f"  Vigencia : {args.dias} días")
print(f"  Vendedor : {vendedor}")
print(f"  Portal   : https://mallen.lat/despacho")
