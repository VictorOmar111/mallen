use crate::engine::osint_scanner::OsintResult;
use chrono::Utc;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn render_ch_html(lang_attr: &str, badge: &str, title: &str, legal_basis: &str, tax_id: &str, osint_box: &str, body: &str) -> Vec<u8> {
    let ts = Utc::now().format("%Y-%m-%d %H:%M UTC");
    let html = format!(
        r#"<!DOCTYPE html>
<html lang="{lang_attr}">
<head>
<meta charset="UTF-8">
<title>{title} — {tax}</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; color: #0f172a; line-height: 1.55; max-width: 860px; margin: 28px auto; padding: 0 22px; }}
  .hdr {{ border-bottom: 2px solid #0f172a; padding-bottom: 12px; margin-bottom: 18px; }}
  .badge {{ font-size: 11px; letter-spacing: 0.08em; text-transform: uppercase; color: #475569; font-weight: 700; }}
  h1 {{ margin: 6px 0; font-size: 21px; }}
  .meta {{ font-size: 12.5px; color: #334155; }}
  .osint-box {{ background: #f8fafc; border-left: 4px solid #0284c7; padding: 11px 14px; font-size: 13px; margin: 14px 0 20px; }}
  h2 {{ font-size: 15.5px; margin-top: 20px; color: #0f172a; border-bottom: 1px solid #e2e8f0; padding-bottom: 4px; }}
  p, li {{ font-size: 13.5px; }}
  .fill {{ background: #fef9c3; padding: 1px 5px; border-radius: 3px; font-weight: 600; }}
  table {{ width: 100%; border-collapse: collapse; margin: 12px 0; font-size: 13px; }}
  th, td {{ border: 1px solid #cbd5e1; padding: 7px 9px; text-align: left; }}
  th {{ background: #f1f5f9; }}
  .ftr {{ margin-top: 28px; padding-top: 10px; border-top: 1px solid #cbd5e1; font-size: 11.5px; color: #64748b; }}
</style>
</head>
<body>
  <div class="hdr">
    <div class="badge">{badge}</div>
    <h1>{title}</h1>
    <div class="meta">{legal_basis} | IDE / UID: {tax} | {ts}</div>
  </div>
  <div class="osint-box">{osint_box}</div>
  {body}
  <div class="ftr">Firma Pericial Mallen • CH ({lang_attr}) • IDE: {tax}</div>
</body>
</html>"#,
        lang_attr = lang_attr,
        badge = esc(badge),
        title = esc(title),
        legal_basis = esc(legal_basis),
        tax = esc(tax_id),
        ts = ts,
        osint_box = osint_box,
        body = body.replace(r#"<span class="fill">[IDE / CHE-XXX.XXX.XXX]</span>"#, &esc(tax_id)).replace(r#"<span class="fill">[IDI / CHE-XXX.XXX.XXX]</span>"#, &esc(tax_id)),
    );
    html.into_bytes()
}

pub fn build_ch_docs_i18n(lang: &str, tax_id: &str, employees: u32, osint: &OsintResult) -> Vec<(String, Vec<u8>)> {
    let is_it = lang.trim().to_lowercase().starts_with("it");
    let tls_fr = if osint.has_ssl { "Actif (TLS)" } else { "Non détecté" };
    let priv_fr = if osint.has_privacy_policy { "Détectée" } else { "Absente / non détectée" };
    let tls_it = if osint.has_ssl { "Attivo (TLS)" } else { "Non rilevato" };
    let priv_it = if osint.has_privacy_policy { "Rilevata" } else { "Assente / non rilevata" };

    if !is_it {
        // --- FRANÇAIS SUISSE (fr-CH) ---
        let badge = "Firma Pericial Mallen • Instrument de conformité (CH / fr-CH)";
        let osint_box = format!(
            "<strong>Télémétrie technique OSINT :</strong> Statut HTTP {} | Chiffrement transport : {} | Déclaration de confidentialité : {} | Effectif déclaré : {} collaborateurs.",
            osint.http_status, tls_fr, priv_fr, employees
        );
        vec![
            (
                "01_Mentions_Legales_Art3_LCD.html".to_string(),
                render_ch_html(
                    "fr-CH",
                    badge,
                    "Mentions légales pour le commerce électronique (Suisse)",
                    "Base légale : Art. 3 al. 1 let. s LCD & Art. 954a CO",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Identité de l'exploitant</h2>
<p><strong>Raison sociale :</strong> <span class="fill">[Raison sociale selon Registre du commerce, p. ex. Exemple SA / Sàrl]</span><br>
<strong>Adresse postale complète :</strong> <span class="fill">[Adresse complète, Suisse]</span><br>
<strong>Numéro IDE / TVA :</strong> <span class="fill">[IDE / CHE-XXX.XXX.XXX]</span><br>
<strong>Courriel de contact direct :</strong> <span class="fill">[contact@entreprise.ch]</span></p>
<h2>2. Transparence des prix et étapes de commande (Art. 3 let. s LCD)</h2>
<p>Tous les prix affichés s'entendent en CHF, TVA incluse. Avant la conclusion du contrat, le client dispose d'un récapitulatif technique permettant de corriger toute erreur de saisie et reçoit une confirmation électronique immédiate.</p>"#,
                ),
            ),
            (
                "02_Declaration_Protection_Donnees_nLPD.html".to_string(),
                render_ch_html(
                    "fr-CH",
                    badge,
                    "Déclaration de protection des données (nLPD)",
                    "Base légale : Art. 19 & Art. 16 nLPD (Loi fédérale sur la protection des données)",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Responsable du traitement</h2>
<p><span class="fill">[Raison sociale]</span>, <span class="fill">[Adresse complète, Suisse]</span>. Contact protection des données : <span class="fill">[privacy@entreprise.ch]</span>.</p>
<h2>2. Finalités et catégories de données</h2>
<p>Nous traitons les données personnelles nécessaires à l'exécution contractuelle, à la sécurité informatique (journaux serveur) et aux obligations légales suisses (CO / Olico).</p>
<h2>3. Communication à l'étranger (Art. 16 nLPD)</h2>
<p>Tout transfert hors Suisse/EEE repose sur une décision d'adéquation du Conseil fédéral ou sur les clauses contractuelles types reconnues par le PFPDT.</p>
<h2>4. Droits des personnes concernées</h2>
<p>Droit d'accès (Art. 25 nLPD), rectification (Art. 32 nLPD), remise/portabilité (Art. 28 nLPD) et opposition. Autorité de surveillance : Préposé fédéral à la protection des données et à la transparence (PFPDT), Berne.</p>"#,
                ),
            ),
            (
                "03_Registre_Activites_Traitement_et_Soustraitance_nLPD.html".to_string(),
                render_ch_html(
                    "fr-CH",
                    badge,
                    "Registre des activités de traitement & Contrat de sous-traitance (nLPD)",
                    "Base légale : Art. 12 & Art. 9 nLPD",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Registre des activités (Art. 12 nLPD)</h2>
<table><tr><th>Activité</th><th>Catégories de données</th><th>Durée de conservation</th><th>Sous-traitants</th></tr>
<tr><td>Gestion clients & facturation</td><td>Identité, coordonnées, pièces comptables</td><td>10 ans (Art. 958f CO)</td><td>Hébergeur / ERP</td></tr>
<tr><td>Site web & formulaires</td><td>Adresse IP, journaux techniques, requêtes</td><td>6–12 mois</td><td>Prestataire cloud</td></tr></table>
<h2>2. Clauses de sous-traitance (Art. 9 nLPD)</h2>
<p>Le sous-traitant ne traite les données que sur instruction documentée du responsable, garantit des mesures techniques et organisationnelles appropriées (Art. 8 nLPD) et notifie sans délai toute violation de la sécurité des données (Art. 24 nLPD).</p>"#,
                ),
            ),
            (
                "04_CFST_6508_et_Enregistrement_Temps_Travail_LTr.html".to_string(),
                render_ch_html(
                    "fr-CH",
                    badge,
                    "Sécurité au travail (CFST 6508) & Enregistrement du temps de travail (LTr)",
                    "Base légale : Directive CFST 6508, Art. 82 LAA & Art. 46 LTr / Art. 73 OLT 1",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Concept de sécurité MSST (CFST 6508)</h2>
<p>L'entreprise <span class="fill">[Raison sociale]</span> applique une solution de branche ou individuelle MSST comprenant l'identification des dangers, la formation des collaborateurs et le plan d'urgence documenté.</p>
<h2>2. Enregistrement du temps de travail (Art. 46 LTr)</h2>
<p>La durée quotidienne et hebdomadaire du travail, les pauses de plus de 30 minutes et le repos compensatoire sont consignés et conservés pendant au moins 5 ans à disposition de l'inspection cantonale du travail.</p>"#,
                ),
            ),
            (
                "05_Directive_Archivage_10_Ans_Olico.html".to_string(),
                render_ch_html(
                    "fr-CH",
                    badge,
                    "Directive interne d'archivage commercial (10 ans — Olico)",
                    "Base légale : Art. 958f CO & Ordonnance sur la tenue et la conservation des livres de comptes (Olico)",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Obligation de conservation décennale</h2>
<p>Les livres de comptes, pièces justificatives, rapports de gestion et rapports de révision sont conservés pendant 10 ans dès la fin de l'exercice sur supports inaltérables ou horodatés (Art. 9 Olico).</p>
<h2>2. Intégrité et contrôle d'accès</h2>
<p>Les archives électroniques font l'objet de sauvegardes chiffrées, d'une journalisation des accès et d'une vérification périodique de lisibilité.</p>"#,
                ),
            ),
            (
                "06_Registre_Ayants_Droit_Economiques_CO_et_Teletravail.html".to_string(),
                render_ch_html(
                    "fr-CH",
                    badge,
                    "Liste des ayants droit économiques (CO) & Règlement télétravail",
                    "Base légale : Art. 697l / 790a CO & Art. 327a CO",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Liste des ayants droit économiques (Art. 697l CO)</h2>
<p>La société <span class="fill">[Raison sociale]</span> tient à jour la liste des personnes physiques détenant seules ou de concert au moins 25% du capital ou des voix, accessible en tout temps en Suisse.</p>
<h2>2. Règlement interne sur le télétravail</h2>
<p>Définit la sécurité des postes (chiffrement disque, VPN), la protection des données hors locaux, le remboursement des frais nécessaires (Art. 327a CO) et le respect des temps de repos LTr.</p>"#,
                ),
            ),
            (
                "07_AIPD_Modele_Art22_nLPD.html".to_string(),
                render_ch_html(
                    "fr-CH",
                    badge,
                    "Modèle d'Analyse d'Impact relative à la Protection des Données (AIPD)",
                    "Base légale : Art. 22 & Art. 23 nLPD",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Description du traitement à risque élevé</h2>
<p><strong>Responsable :</strong> <span class="fill">[Raison sociale]</span> | <strong>Système évalué :</strong> <span class="fill">[Nom du système / outil]</span>.</p>
<h2>2. Évaluation des risques et mesures d'atténuation</h2>
<ul><li>Minimisation des données et pseudonymisation dès la conception (Art. 7 nLPD).</li>
<li>Chiffrement en transit (TLS) et au repos, contrôle d'accès basé sur les rôles.</li>
<li>Consultation préalable du PFPDT (Art. 23 nLPD) uniquement si un risque élevé subsiste après mesures.</li></ul>"#,
                ),
            ),
        ]
    } else {
        // --- ITALIANO SVIZZERO (it-CH) ---
        let badge = "Firma Pericial Mallen • Strumento di conformità (CH / it-CH)";
        let osint_box = format!(
            "<strong>Telemetria tecnica OSINT:</strong> Stato HTTP {} | Crittografia trasporto: {} | Informativa privacy: {} | Organico dichiarato: {} collaboratori.",
            osint.http_status, tls_it, priv_it, employees
        );
        vec![
            (
                "01_Note_Legali_Art3_LCS.html".to_string(),
                render_ch_html(
                    "it-CH",
                    badge,
                    "Note legali per il commercio elettronico (Svizzera)",
                    "Base legale: Art. 3 cpv. 1 lett. s LCS & Art. 954a CO",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Identità del gestore</h2>
<p><strong>Ragione sociale:</strong> <span class="fill">[Ragione sociale secondo Registro di commercio, es. Esempio SA / Sagl]</span><br>
<strong>Indirizzo postale completo:</strong> <span class="fill">[Indirizzo completo, Svizzera]</span><br>
<strong>Numero IDI / IVA:</strong> <span class="fill">[IDI / CHE-XXX.XXX.XXX]</span><br>
<strong>E-mail di contatto diretto:</strong> <span class="fill">[contatto@azienda.ch]</span></p>
<h2>2. Trasparenza dei prezzi e fasi d'ordine (Art. 3 lett. s LCS)</h2>
<p>Tutti i prezzi indicati sono espressi in CHF, IVA inclusa. Prima della conclusione del contratto il cliente dispone di un riepilogo tecnico per correggere eventuali errori e riceve conferma elettronica immediata.</p>"#,
                ),
            ),
            (
                "02_Informativa_Protezione_Dati_nLPD.html".to_string(),
                render_ch_html(
                    "it-CH",
                    badge,
                    "Informativa sulla protezione dei dati (nLPD)",
                    "Base legale: Art. 19 & Art. 16 nLPD (Legge federale sulla protezione dei dati)",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Titolare del trattamento</h2>
<p><span class="fill">[Ragione sociale]</span>, <span class="fill">[Indirizzo completo, Svizzera]</span>. Contatto protezione dati: <span class="fill">[privacy@azienda.ch]</span>.</p>
<h2>2. Finalità e categorie di dati</h2>
<p>Trattiamo i dati personali necessari all'esecuzione contrattuale, alla sicurezza informatica e agli obblighi di conservazione previsti dal diritto svizzero (CO / Olico).</p>
<h2>3. Comunicazione all'estero (Art. 16 nLPD)</h2>
<p>Ogni trasferimento al di fuori di Svizzera/SEE avviene sulla base di una decisione di adeguatezza del Consiglio federale o delle clausole contrattuali standard riconosciute dall'IFPDT.</p>
<h2>4. Diritti degli interessati</h2>
<p>Diritto d'accesso (Art. 25 nLPD), rettifica (Art. 32 nLPD) e consegna/portabilità (Art. 28 nLPD). Autorità di vigilanza: Incaricato federale della protezione dei dati e della trasparenza (IFPDT), Berna.</p>"#,
                ),
            ),
            (
                "03_Registro_Attivita_Trattamento_e_Responsabile_nLPD.html".to_string(),
                render_ch_html(
                    "it-CH",
                    badge,
                    "Registro delle attività di trattamento & Contratto di elaborazione su incarico (nLPD)",
                    "Base legale: Art. 12 & Art. 9 nLPD",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Registro delle attività (Art. 12 nLPD)</h2>
<table><tr><th>Attività</th><th>Categorie di dati</th><th>Conservazione</th><th>Responsabili esterni</th></tr>
<tr><td>Gestione clienti e fatturazione</td><td>Anagrafica, contatti, giustificativi</td><td>10 anni (Art. 958f CO)</td><td>Hosting / ERP</td></tr>
<tr><td>Sito web e moduli</td><td>Indirizzo IP, log tecnici, richieste</td><td>6–12 mesi</td><td>Fornitore cloud</td></tr></table>
<h2>2. Clausole per il responsabile del trattamento (Art. 9 nLPD)</h2>
<p>Il responsabile tratta i dati esclusivamente su istruzione documentata del titolare, adotta misure tecniche e organizzative adeguate (Art. 8 nLPD) e notifica senza indugio ogni violazione della sicurezza dei dati (Art. 24 nLPD).</p>"#,
                ),
            ),
            (
                "04_CFSL_6508_e_Registrazione_Tempo_Lavoro_LL.html".to_string(),
                render_ch_html(
                    "it-CH",
                    badge,
                    "Sicurezza sul lavoro (CFSL 6508) & Registrazione del tempo di lavoro (LL)",
                    "Base legale: Direttiva CFSL 6508, Art. 82 LAINF & Art. 46 LL / Art. 73 OLL 1",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Concetto di sicurezza MSSL (CFSL 6508)</h2>
<p>L'azienda <span class="fill">[Ragione sociale]</span> applica una soluzione settoriale o individuale MSSL che comprende l'identificazione dei pericoli, la formazione del personale e il piano di emergenza documentato.</p>
<h2>2. Registrazione della durata del lavoro (Art. 46 LL)</h2>
<p>La durata giornaliera e settimanale del lavoro, le pause superiori a 30 minuti e i riposi compensativi sono registrati e conservati per almeno 5 anni a disposizione dell'ispettorato cantonale del lavoro.</p>"#,
                ),
            ),
            (
                "05_Direttiva_Archiviazione_10_Anni_Olico.html".to_string(),
                render_ch_html(
                    "it-CH",
                    badge,
                    "Direttiva interna di archiviazione commerciale (10 anni — Olico)",
                    "Base legale: Art. 958f CO & Ordinanza sui libri di commercio (Olico)",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Obbligo decennale di conservazione</h2>
<p>I libri di commercio, i giustificativi contabili, la relazione sulla gestione e il rapporto di revisione sono conservati per 10 anni dalla fine dell'esercizio su supporti inalterabili (Art. 9 Olico).</p>
<h2>2. Integrità e controllo degli accessi</h2>
<p>Gli archivi elettronici sono protetti da backup cifrati, registrazione degli accessi e verifiche periodiche di leggibilità.</p>"#,
                ),
            ),
            (
                "06_Elenco_Aventi_Diritto_Economico_CO_e_Telelavoro.html".to_string(),
                render_ch_html(
                    "it-CH",
                    badge,
                    "Elenco degli aventi diritto economico (CO) & Regolamento telelavoro",
                    "Base legale: Art. 697l / 790a CO & Art. 327a CO",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Elenco degli aventi diritto economico (Art. 697l CO)</h2>
<p>La società <span class="fill">[Ragione sociale]</span> mantiene aggiornato l'elenco delle persone fisiche che detengono da sole o di concerto almeno il 25% del capitale o dei diritti di voto, accessibile in qualsiasi momento in Svizzera.</p>
<h2>2. Regolamento interno sul telelavoro</h2>
<p>Disciplina la sicurezza dei dispositivi (crittografia, VPN), la protezione dei dati fuori sede, il rimborso delle spese necessarie (Art. 327a CO) e il rispetto dei tempi di riposo secondo la LL.</p>"#,
                ),
            ),
            (
                "07_DPIA_Modello_Art22_nLPD.html".to_string(),
                render_ch_html(
                    "it-CH",
                    badge,
                    "Modello di Valutazione d'Impatto sulla Protezione dei Dati (DPIA)",
                    "Base legale: Art. 22 & Art. 23 nLPD",
                    tax_id,
                    &osint_box,
                    r#"<h2>1. Descrizione del trattamento a rischio elevato</h2>
<p><strong>Titolare:</strong> <span class="fill">[Ragione sociale]</span> | <strong>Sistema valutato:</strong> <span class="fill">[Nome del sistema / strumento]</span>.</p>
<h2>2. Valutazione dei rischi e misure di mitigazione</h2>
<ul><li>Minimizzazione dei dati e pseudonimizzazione sin dalla progettazione (Art. 7 nLPD).</li>
<li>Crittografia in transito (TLS) e a riposo, controllo degli accessi basato sui ruoli.</li>
<li>Consultazione preventiva dell'IFPDT (Art. 23 nLPD) qualora permanga un rischio elevato.</li></ul>"#,
                ),
            ),
        ]
    }
}
