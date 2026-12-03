import argparse, csv, json, os, random, re, sqlite3, time, urllib.request

CSV_PATH = "data/campana_100_calientes.csv"
DB_PATH = "data/wa_crm.sqlite"
SENT_LOG = "data/wa_campaign_sent.log"
TOKEN = os.environ.get("BRIDGE_SHARED_TOKEN", "").strip()

BRIDGE_MAP = {
    "MX_3036": "http://127.0.0.1:3036/send",
    "SK_3035": "http://127.0.0.1:3035/send",
}

def load_optouts():
    conn = sqlite3.connect(DB_PATH)
    rows = conn.execute("SELECT phone FROM wa_optout").fetchall()
    conn.close()
    return {re.sub(r"\D+", "", r[0])[-10:] for r in rows if r[0]}

def load_sent():
    if not os.path.exists(SENT_LOG):
        return set()
    with open(SENT_LOG, "r", encoding="utf-8") as f:
        return {line.strip().split(",")[0] for line in f if line.strip()}

def save_opener_to_crm(last10, text):
    conn = sqlite3.connect(DB_PATH)
    conn.execute("INSERT INTO wa_messages (phone, role, text) VALUES (?, 'model', ?)", (last10, text))
    conn.commit()
    conn.close()

def display_name(empresa, dominio):
    if not empresa or "SIN NOMBRE" in empresa.upper() or len(empresa) > 48:
        if dominio:
            return dominio.replace("www.", "")
    return empresa

def sector_angle(module, stack, dominio):
    m = (module or "").upper()
    dom_txt = f" en {dominio.replace('www.', '')}" if dominio else ""
    if "ECOMMERCE" in m or "PROFECO" in m:
        tech = f" ({stack})" if stack else ""
        return (
            f"en negocios con operación en línea{dom_txt}{tech}, lo que más se revisa hoy es "
            f"cumplimiento de comercio electrónico ante PROFECO (Art. 76 Bis), políticas de privacidad y "
            f"materialidad de contratos ante el SAT"
        )
    if "COOKIES" in m or "ARCO" in m:
        return (
            f"en empresas que captan datos de clientes{dom_txt}, los puntos más auditados son "
            f"el Aviso de Privacidad integral, gestión de derechos ARCO (LFPDPPP) y blindaje laboral STPS"
        )
    if "AVISO_PRIVACIDAD" in m or "MATERIALIDAD" in m:
        return (
            f"en operaciones empresariales como la suya{dom_txt}, lo que más suele observarse en una "
            f"revisión es la fecha cierta y materialidad de contratos ante el SAT (Art. 69-B), el aviso de privacidad web y actas de cumplimiento STPS"
        )
    return (
        f"en empresas de su giro, los puntos críticos que hoy revisan con más rigor las autoridades son "
        f"materialidad fiscal ante el SAT (Art. 69-B), comisiones obligatorias STPS y cumplimiento de privacidad LFPDPPP"
    )

def build_message(row):
    name = display_name(row["empresa"], row["dominio"])
    angle = sector_angle(row.get("recommended_module"), row.get("tech_stack"), row.get("dominio"))
    multa = float(row.get("multa_mxn") or 0)
    giro = (row.get("giro_denue") or "").strip()
    estrato = (row.get("estrato_denue") or "").strip()

    if giro and estrato:
        context_denue = f"para una operación de {estrato} en {giro}, "
        multa_clause = (
            f" (con base en su estrato oficial INEGI, el cálculo preventivo estima una exposición de ${multa:,.2f} MXN ante una inspección sin expediente)"
            if multa > 0 else ""
        )
    else:
        context_denue = ""
        multa_clause = (
            f" (en empresas de su perfil estimamos una exposición cercana a ${multa:,.0f} MXN ante una inspección sin expediente)"
            if multa > 0 else ""
        )

    return (
        f"Hola equipo de {name}, soy Víctor Omar, desarrollador del sistema de auditoría preventiva en Firma Mallen "
        f"(ayudamos a empresas en México a blindar su expediente antes de inspecciones y evitar multas). "
        f"Les escribo a partir de registros públicos del DENUE/INEGI porque {context_denue}{angle}{multa_clause}.\n\n"
        f"Generamos una radiografía preventiva gratuita con los puntos clave que conviene cubrir en su operación "
        f"para evitar sanciones y estar listos ante auditorías o altas de proveedor. ¿Gustan que se las comparta por aquí sin costo?"
    )

def send_wa(url, to_e164, text):
    req = urllib.request.Request(
        url,
        data=json.dumps({"to": to_e164, "text": text}).encode("utf-8"),
        headers={"Content-Type": "application/json", "x-bridge-token": TOKEN},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=15) as r:
        return json.loads(r.read().decode("utf-8"))

ap = argparse.ArgumentParser()
ap.add_argument("--dry-run", action="store_true")
ap.add_argument("--max-mx", type=int, default=15)
ap.add_argument("--max-sk", type=int, default=20)
ap.add_argument("--min-wait", type=int, default=75)
ap.add_argument("--max-wait", type=int, default=140)
args = ap.parse_args()

optouts, sent = load_optouts(), load_sent()
counts = {"MX_3036": 0, "SK_3035": 0}
caps = {"MX_3036": args.max_mx, "SK_3035": args.max_sk}
queue = []

with open(CSV_PATH, "r", encoding="utf-8") as f:
    for row in csv.DictReader(f):
        linea, last10 = row["linea"], row["last10"]
        if last10 in optouts or last10 in sent or counts[linea] >= caps[linea]:
            continue
        counts[linea] += 1
        queue.append(row)

print(f"Modo: {'DRY-RUN' if args.dry_run else 'ENVÍO REAL'} | Cola: {len(queue)} (MX_3036={counts['MX_3036']}, SK_3035={counts['SK_3035']})\n")

for i, row in enumerate(queue):
    linea, to_e164 = row["linea"], row["wa_e164"]
    msg = build_message(row)
    print(f"[{i+1}/{len(queue)}] ({linea}) -> {to_e164} | {row['empresa']} | mod={row['recommended_module']}")
    print(f"{msg}\n" + "-" * 65)
    if args.dry_run:
        continue
    try:
        res = send_wa(BRIDGE_MAP[linea], to_e164, msg)
        save_opener_to_crm(row["last10"], msg)
        print(f"  ✓ Enviado y guardado en CRM: {res}")
        with open(SENT_LOG, "a", encoding="utf-8") as lf:
            lf.write(f"{row['last10']},{to_e164},{linea},{int(time.time())}\n")
    except Exception as e:
        print(f"  ✗ Error: {e}")
    if i < len(queue) - 1:
        w = random.randint(args.min_wait, args.max_wait)
        print(f"  ⏳ Esperando {w}s...")
        time.sleep(w)
