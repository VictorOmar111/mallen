#!/usr/bin/env python3
import argparse, datetime, sqlite3, sys
from pathlib import Path

DB_PATH = Path(__file__).resolve().parent.parent / "data" / "mallen_prod.db"

p = argparse.ArgumentParser(description="Lista o revoca llaves piloto de Mallen Core")
sub = p.add_subparsers(dest="cmd", required=True)
sub.add_parser("listar", help="Muestra todas las cuentas piloto")
rev = sub.add_parser("revocar", help="Desactiva una llave piloto")
rev.add_argument("api_key", help="API Key a desactivar")
args = p.parse_args()

con = sqlite3.connect(str(DB_PATH), timeout=10)
if args.cmd == "listar":
    rows = con.execute(
        """
        SELECT api_key, partner_name, email, credits_remaining, trial_expires_at, active, sales_rep
        FROM agency_accounts
        WHERE plan = 'piloto_cortesia' OR api_key LIKE 'MALLEN-PILOT-%'
        ORDER BY active DESC, trial_expires_at DESC
        """
    ).fetchall()
    if not rows:
        print("No hay cuentas piloto registradas.")
    for k, name, email, cred, exp, act, rep in rows:
        exp_str = datetime.datetime.fromtimestamp(exp).strftime("%Y-%m-%d") if exp else "N/A"
        st = "ACTIVA" if act else "REVOCADA"
        print(f"[{st}] {k} | {name} ({email}) | Créditos: {cred} | Vence: {exp_str} | Rep: {rep}")
elif args.cmd == "revocar":
    cur = con.execute("UPDATE agency_accounts SET active = 0 WHERE api_key = ?", (args.api_key.strip(),))
    con.commit()
    if cur.rowcount == 0:
        sys.exit(f"No se encontró la llave: {args.api_key}")
    print(f"✓ Llave revocada: {args.api_key}")
con.close()
