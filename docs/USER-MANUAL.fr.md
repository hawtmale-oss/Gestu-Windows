# Gestu Desktop for Windows — Manuel de l'utilisateur

Bienvenue. Ce manuel suppose que vous n'avez jamais utilisé un
agent de codage IA auparavant. Il explique chaque terme en mots
simples dès sa première apparition, et il vous montre comment
faire chaque chose en étapes numérotées courtes.

Si vous ne devez retenir qu'une seule idée, retenez celle-ci :

> **Gestu travaille sur une copie sûre de votre dossier. Votre
> dossier d'origine ne change que lorsque vous touchez Keep.**

Tout le reste de ce manuel n'est que le détail autour de cette idée.

---

## 1. Bienvenue — ce qu'est Gestu, en 30 secondes

Gestu Desktop est une application Windows qui vous permet de
demander à un assistant IA — un **model**, c'est-à-dire le
« cerveau » IA qui fait le travail — de lire et de modifier des
fichiers dans un dossier de votre ordinateur, tout en gardant le
contrôle de ce qui arrive réellement dans votre dossier.

Vous décrivez ce que vous voulez en phrases simples. Gestu fait
le travail dans une copie séparée. Vous lisez ce qui a changé.
Vous décidez : conserver, demander des changements, ou tout jeter.

### L'idée principale : les copies sûres

Un **worktree** (aussi appelé **safe copy**) est une copie de
votre dossier projet créée pour un seul travail. Votre dossier
d'origine n'est pas touché tant que vous ne choisissez pas Keep.

Ce seul choix de conception vous donne trois propriétés de sûreté :

1. **Rien ne se perd par accident.** Tant que vous n'approuvez
   pas, chaque changement vit dans la copie, pas dans votre dossier.
2. **Vous pouvez comparer avant de valider.** Gestu vous montre un
   **diff** — une liste fichier par fichier de exactement ce qui a
   changé, en lignes ajoutées/supprimées lisibles — avant que vous
   ne décidiez quoi que ce soit.
3. **Les travaux peuvent tourner en parallèle.** Chaque travail
   obtient sa propre copie et sa propre **branch** (une ligne
   nommée de versions enregistrées de votre projet), de sorte que
   deux travaux ne se percutent jamais.

### Les trois façons d'utiliser Gestu

- **Chat** — parler à l'assistant, poser des questions, rédiger
  des textes, lire des fichiers. Idéal pour réfléchir à voix haute.
- **Projects** — confier à Gestu un travail dans un dossier
  (« corriger le test de connexion »), le regarder travailler dans
  une copie sûre, puis relire et faire Keep.
- **Harness** — une vue d'atelier pour ceux qui aiment regarder
  les fichiers et lancer des commandes eux-mêmes pendant que
  l'assistant travaille.

Vous n'avez pas besoin d'une quatrième chose. La plupart du
temps, Chat et Projects suffisent.

### Les mots que vous rencontrerez sans cesse

**Job** (un morceau de travail), **preset** (le niveau d'accès —
Safe, Standard ou Full access — sous lequel tourne un travail),
**gate** (une question d'autorisation ; sans réponse, elle expire
en « No »), **dispatch** (démarrer un travail), et **Keep**
(approuver le travail d'un job dans votre vrai dossier).
Définitions complètes : chapitre 16.

---

## 2. Installation et premier lancement

### Installer Gestu

1. Téléchargez le fichier d'installation, `Gestu-<version>.msi`,
   depuis la page ou le message où vous l'avez obtenu. Un fichier
   `.msi` est le paquet d'installation Windows normal.
2. Double-cliquez sur le fichier `.msi`.
3. Suivez les invites de l'installation. Gestu s'installe par
   utilisateur — pour votre seul compte Windows — et ajoute des
   raccourcis au menu Démarrer (et sur le bureau, si proposé).
4. Si Windows SmartScreen vous avertit qu'il a protégé votre PC :
   cet avertissement apparaît quand un programme d'installation
   est nouveau ou non signé. Choisissez **More info → Run anyway**
   uniquement si vous avez téléchargé le fichier depuis une
   source de confiance. Si vous ne savez pas d'où vient le
   fichier, ne le lancez pas.

### Où Gestu conserve ses données

Gestu stocke ses paramètres, ses discussions et ses registres de
projets dans :

```text
%LOCALAPPDATA%\Gestu Data
```

Ce chemin de dossier signifie : le dossier de données d'applications
locales du profil utilisateur Windows, dans un sous-dossier nommé
`Gestu Data`. Quelques fichiers importants y résident :

- `conversations.db` — vos discussions et registres de travaux.
- `mobile.port` — les détails d'appairage du téléphone tant que
  la fenêtre d'appairage est ouverte (chapitre 11). Traitez-le
  comme secret tant que l'appairage est ouvert.
- `webhook.port` — les détails du déclencheur planifié (chapitre 9).
- `debug.port` — le fichier du jeton de ligne de commande
  (chapitre 12). Ne partagez jamais ce fichier : il donne un
  contrôle total de l'application en cours d'exécution.

Si vous devez un jour déplacer les données de Gestu, vous pouvez
définir la variable d'environnement `GESTU_HOME` sur un autre
dossier avant le lancement ; sinon, le dossier ci-dessus est utilisé.

### Premier lancement sous Windows 3.0

Windows recommande **Run AI on this PC**. Ajoutez un dossier de modèles
ou importez un fichier GGUF. Choisissez **Check fit** avant **Select**.
Le MSI inclut un moteur pour processeur. Les modèles sont à fournir séparément.

**Use my API key** ouvre la liste des fournisseurs. Choisissez un service,
entrez votre clé et le modèle, puis cliquez sur **Save Credentials**.
Votre fournisseur vous facture directement. **Try Gestu Cloud** est facultatif.
La connexion se fait au premier envoi. **Total Privacy** bloque les services
distants. Les mises à jour conservent vos services et vos préférences.

- **Plan my day** prépare un brouillon. Envoyez-le, puis indiquez vos
  trois priorités. Après la réponse, vérifiez l’heure locale et le
  texte avant de choisir **Set check-in**. Si l’horaire est ambigu,
  entrez vous-même l’heure. Gardez Gestu ouvert pour recevoir le rappel.
- **Remember** et **Reminder** préparent des brouillons modifiables.
  Après une réponse, vous pouvez enregistrer une préférence, afficher
  **Upcoming** ou préparer une demande pour extraire les actions d’un
  PDF ou d’un fichier texte. **Hide this suggestion** masque ce type
  de suggestion sur ce PC.
- **Your week with Gestu** résume les sept derniers jours du profil local.
  **Resume chat** reprend la discussion non archivée la plus récente
  ayant reçu une réponse pendant cette période.

L’essai unique donne droit à **cinq réponses dans le nuage** par utilisateur
Windows sur ce PC, tous profils confondus. Il ne se renouvelle pas chaque mois.
Les échecs de connexion ne comptent pas. Le mode vocal partage ce même quota.
Les tâches planifiées ne peuvent pas utiliser l’essai.

Pro (7,99 $ US par mois) comprend un quota mensuel. Pro Unlock (29,99 $ US
en un seul paiement) n’ajoute aucune réponse dans le nuage. Les deux offres
débloquent les outils avancés et la planification illimitée.

### Assistant de configuration facultatif

Si l’assistant s’ouvre sur un profil sans service configuré, vous pouvez
revenir en arrière ou le passer. Ces choix restent disponibles dans Settings.
#### Étape 1 — Welcome

1. Lisez la courte introduction.
2. Choisissez comment vous utiliserez Gestu : **Everyday**
   (discussion calme, un panneau Today focus, et la voix) ou
   **Workbench** (la vue Harness complète avec fichiers et commandes).
3. Touchez **Continue**.

Les deux choix sont des vues, pas des verrous. Vous pouvez ouvrir
le Harness à tout moment, quel que soit celui choisi ici.

#### Étape 2 — Privacy

Vous choisissez une limite de confidentialité :

1. **Hybrid Local + Cloud** — utiliser des outils
   et des modèles locaux aux côtés de fournisseurs cloud dès que
   vous le choisissez.
2. **Total Privacy Mode** — zéro trafic réseau sortant. Gestu se
   limite aux modèles et outils tournant sur ce PC. Remarque :
   avec Total Privacy activé, Gestu ne peut pas vérifier les
   mises à jour, récupérer des pages web ni utiliser de modèles cloud.
3. En option, activez **Automatic update checks**. Activée, Gestu
   vérifie discrètement une fois par jour s'il existe une nouvelle
   version et affiche un badge quand une version est prête. Un
   téléchargement exige toujours votre clic — Gestu ne télécharge
   ni n'installe jamais dans votre dos. C'est **désactivé par
   défaut** ; vous l'activez ici ou plus tard dans Settings.

Touchez **Continue**.

#### Étape 3 — Voice

Choisissez comment les réponses doivent être lues :

1. **Quiet Text Mode** (default) — les réponses apparaissent en
   texte. Vous pouvez toujours toucher le bouton microphone ou
   appuyer sur F9 à tout moment pour parler.
2. **Read Replies Aloud** — Gestu lit les réponses terminées à
   voix haute avec votre voix Windows.

Dans les deux cas, la parole utilise les voix Windows intégrées
sur votre PC. Touchez **Continue**.

#### Étape 4 — Models

Un **model** est le cerveau IA. Vous choisissez comment Gestu
en obtient un :

1. **Local AI on this PC** (recommandé) — exécuter des fichiers de modèle sur
   votre propre PC. **GGUF** est un format de fichier pour les
   modèles IA locaux. Cela fonctionne entièrement hors ligne.
2. **Hybrid Local + Cloud** — mélanger des modèles
   locaux avec des services cloud quand vous le souhaitez.
3. **Cloud AI / Bring Your Own Key** — connecter un service cloud
   (appelé **provider**) avec votre propre **API key** — un code
   secret que le service vous donne pour savoir que vous payez.
   Les choix de départ affichés incluent Gestu Pro, OpenAI,
   Anthropic, Gemini, DeepSeek et OpenRouter. En choisir un ici
   le marque seulement comme votre point de départ ; vous collez
   la clé réelle plus tard dans Settings → Services & Local AI
   (chapitre 3).

Choisir Total Privacy à l'étape 2 force la voie locale ici, car
les modèles cloud ont besoin d'internet.

Touchez **Continue**.

#### Étape 5 — Ready

1. Vérifiez le résumé : style d'espace de travail, confidentialité,
   voix, modèles.
2. Touchez **Get Started**.

### Réglages sensés par défaut

- Le preset de sécurité enregistré vaut par défaut **Safe** tant
  que vous ne choisissez pas autre chose (le chapitre 8 explique
  les presets). Le formulaire de nouveau travail dans Projects
  affiche les résumés des presets juste sous le formulaire, de
  sorte que vous voyez toujours ce que vous avez choisi avant de
  démarrer.
- Le Harness démarre en mode sandbox **Read-Only** — un **sandbox**
  est une zone cloisonnée où l'assistant peut regarder sans
  pouvoir modifier (chapitre 10).
- Les vérifications automatiques de mises à jour sont **désactivées**
  sauf si vous les avez activées pendant Privacy ou dans Settings.

---

## 3. Models & providers
Vous avez besoin d'au moins un modèle fonctionnel avant que Chat
ou Projects puisse faire quoi que ce soit d'utile. Ce chapitre
couvre la page **Services & Local AI** dans Settings.

**Vocabulaire pour ce chapitre :**

- **Provider** — une entreprise/un service qui vend l'accès à des
  modèles, comme OpenAI ou Anthropic. Gestu Pro est le service
  géré propre à Gestu.
- **API key** — le code secret qu'un provider vous donne. Gestu
  le stocke sur ce PC.
- **Base URL** — l'adresse web à laquelle Gestu s'adresse pour un
  provider. La plupart des providers la remplissent pour vous ;
  vous ne la modifiez que pour des services personnalisés ou
  auto-hébergés.
- **Fallback** — si le premier provider échoue, Gestu essaie le
  suivant dans votre liste.

### Activer un provider et coller votre clé

1. Ouvrez **Settings** (Ctrl+,) → **Services & Local AI**.
2. Les providers sont regroupés en cartes. Développez le groupe
   du service souhaité.
3. Activez le provider (**on**) (l'interrupteur d'activation sur
   sa carte).
4. Collez votre API key dans le champ de clé. Le bouton œil
   affiche ou masque ce que vous avez saisi.
5. Si votre service utilise une autre adresse, modifiez le champ
   **Base URL**. Pour les providers standard, laissez-le tel que
   rempli.
6. Touchez **Save** (ou le contrôle d'enregistrement sur la carte).
7. Touchez **Fetch Models** pour charger la liste des modèles que
   ce service propose, puis choisissez le modèle voulu dans le
   sélecteur de modèle de Chat.

L'ordre compte : les providers sont essayés dans l'ordre de la
liste. Utilisez les flèches haut/bas d'une carte (**Provider order
& fallback**) pour déplacer un provider plus tôt ou plus tard.
Désactiver un provider le retire de la rotation sans supprimer
votre clé.

### Ajouter un autre provider

1. Sur la page Services, touchez **Add provider**.
2. Choisissez le service dans le menu déroulant.
3. Collez son API key (et un Base URL personnalisé seulement si
   le service vous l'a dit).
4. Touchez **Fetch Models**, choisissez un modèle, enregistrez, et
   utilisez les flèches pour le placer dans votre ordre de fallback.

### Exécuter des modèles sur votre propre PC (Local Models)

Les modèles locaux tournent sur votre ordinateur — pas
d'internet, pas de frais par message, et rien ne quitte la
machine. Trois formats de fichiers de modèle sont pris en charge :

- **GGUF** — le format courant pour les modèles locaux exécutés
  par le moteur intégré.
- **Basalt** — des packs de modèles (fichiers `.basalt`) exécutés
  par le moteur Basalt.
- **SafeTensors** — des dossiers de fichiers de modèle au format
  utilisé par les sites de modèles ouverts comme Hugging Face.

Pour les utiliser :

1. Dans **Services & Local AI**, trouvez **Local Models**.
2. Ajoutez le dossier qui contient vos fichiers de modèle (par
   exemple `E:\Models`). Les modèles sont utilisés **sur place** —
   Gestu les lit depuis ce dossier ; il ne copie pas des gigaoctets
   de fichiers.
3. Cliquez sur **Check hardware** pour voir la mémoire vive et la
   mémoire vidéo disponibles après déduction de la réserve du système.
   Utilisez **Check fit** à côté du modèle pour estimer ses besoins.
   Ces deux commandes ne chargent aucun modèle.
4. Choisissez un modèle dans la liste au démarrage d'une
   discussion ou d'un travail.

Gestu vérifie à nouveau la mémoire avant chaque démarrage local,
y compris lors d’un nouvel essai sur processeur pour un modèle GGUF.
La mesure tient compte des modèles déjà chargés. Si le démarrage est
bloqué, fermez les applications inutilisées ou choisissez un modèle
plus petit. Pour GGUF, vous pouvez aussi choisir la taille de contexte
suggérée dans **Local Engines** → **Context Window Size**. Gestu peut
réduire le cache pour cette session sans modifier les réglages enregistrés.

La mesure de la mémoire vidéo exige actuellement un seul GPU NVIDIA
visible par `nvidia-smi`. GGUF peut utiliser le processeur si la mémoire
vive suffit. Basalt et SafeTensors exigent les deux mesures. Un moteur
personnalisé peut dépasser l’estimation. Les serveurs externes gèrent
leur propre mémoire.

**Local Engines** affiche la dernière mesure pour un modèle géré par
Gestu. Si la mémoire vive ou vidéo reste faible, Gestu décharge le
modèle dès qu’il est inactif. Une réponse en cours peut continuer si
seule la mémoire vidéo manque. En cas de pénurie critique de mémoire
vive, Gestu peut interrompre un chargement ou une réponse. Gestu
affiche la raison et attend votre intervention. Libérez de la mémoire
ou réduisez le contexte avant de réessayer. Le réglage **Never** du
délai d’inactivité laisse cette protection active.

### Emportez votre propre agent CLI (Claude Code, Codex…)

Si vous utilisez déjà un agent de codage en ligne de commande, vous
pouvez l'exécuter comme modèle de discussion Gestu plutôt que de
changer d'application :

1. Installez le CLI de l'agent et vérifiez qu'il fonctionne dans un
   terminal (par exemple `claude` ou `codex`).
2. Dans **Services & Local AI**, ouvrez **Add provider** et choisissez
   **Local CLI agent**.
3. Dans son champ **Custom Base URL**, saisissez la commande que
   Gestu doit exécuter, par exemple `claude -p {prompt}` ou
   `codex exec {prompt}`. Enregistrez les identifiants.
4. Choisissez **Local CLI agent** dans le menu du modèle de
   discussion et discutez comme d'habitude.

Comment ça fonctionne : sans `{prompt}`, Gestu écrit la conversation
sur l'entrée standard de l'agent ; avec `{prompt}`, le texte de la
conversation est placé là où se trouve le marqueur. L'agent effectue
son propre travail sur les fichiers et les commandes en interne —
les outils de Gestu ne sont pas transmis — et sa réponse imprimée
devient la réplique. Arrêter une réponse arrête aussi le processus de
l'agent. Les tâches exécutées par un agent CLI suivent le même preset
et les mêmes validations que n'importe quelle tâche.

### Local Engines

La section **Local Engines** configure les programmes qui
exécutent réellement les modèles locaux :

- **llama-server.exe (GGUF)** — le moteur pour les modèles GGUF.
  Il inclut des réglages comme le déchargement GPU (la part du
  modèle exécutée sur votre carte graphique).
- **Basalt / Adamant (basalt.exe)** — le moteur pour les packs Basalt.
- **SafeTensors Runtime** — détecte automatiquement des exécuteurs
  comme mistralrs-server, vLLM, SGLang ou transformers, ou vous
  laisse saisir une commande personnalisée. Les dossiers
  Hugging Face standard (Llama, Qwen, Gemma, Mistral) tournent
  sur place.

La plupart des utilisateurs n'ont jamais besoin de toucher aux
réglages des moteurs. Si un modèle local ne démarre pas, vérifiez
ici que le bon moteur a été trouvé.

### Un repère important : l'effort de réflexion

À quel point un modèle « réfléchit » avant de répondre n'est
**pas** réglé sur cette page. Il se trouve dans **Chat**, dans la
zone du sélecteur de modèle sous la boîte de message : le chip
**Thinking** vous laisse choisir l'effort de réflexion à utiliser.
Settings → Services ne concerne que les providers et modèles qui
*existent*.

---

## 4. Chat, au quotidien

Chat est l'écran d'accueil : une conversation avec l'assistant.
Les messages que vous envoyez font partie de l'historique de
cette conversation.

### Envoyer un message

1. Cliquez dans la boîte de message en bas (le **composer**).
2. Tapez votre message.
3. Appuyez sur **Enter** pour envoyer, ou touchez le bouton
   d'envoi (↑).

### Coordonner les agents et parcourir les fichiers

Ouvrez **Agents** dans Chat pour suivre les agents de la conversation.
Activez **Automatic delegation** pour laisser Chat répartir les tâches
complexes. Chaque agent peut entraîner des frais d’inférence. Sinon,
demandez la délégation au cas par cas. **Summarize results in Chat**
regroupe les résultats dans la conversation.

Dans **Files**, choisissez **Open folder**. Dépliez les dossiers et
sélectionnez un fichier. **Full screen** ouvre l’aperçu en plein écran.
Appuyez sur **Échap** pour en sortir. **Folders** ramène à l’arborescence.
Au-delà de 256 Ko, seul un extrait en lecture seule est affiché.

### Mentionner des fichiers avec @

Taper `@` suivi d'une partie d'un nom de fichier suggère des
fichiers du dossier d'espace de travail actuel. Cliquez sur une
suggestion (ou continuez à taper) pour l'insérer, comme
`@src/logger.rs`. Cela dit à Gestu exactement quel fichier vous
voulez dire, au lieu de le laisser deviner.

### Joindre des fichiers par glisser-déposer

1. Glissez un fichier depuis l'Explorateur de fichiers sur la
   fenêtre Chat et déposez-le sur le composer.
2. Les fichiers deviennent des pièces jointes à votre prochain
   message.
3. Glisser un **folder** insère plutôt une mention `@` de ce
   dossier dans votre texte.

Vous pouvez aussi coller une image ou un fichier copié dans le
composer avec Ctrl+V pour le joindre.

### Orienter pendant que Gestu répond

Pendant qu'une réponse arrive en continu (mot après mot), votre
boîte de message reste utilisable. C'est ce qu'on appelle le
**steering** : réorienter la réponse en plein vol au lieu
d'attendre qu'elle se termine.

1. Tapez votre correction ou votre instruction supplémentaire.
2. Appuyez sur **Enter** — l'application vous indique « Enter
   steers the reply · Esc stops » pendant la diffusion.
3. Votre message est mis en file d'attente et des **steering chips**
   apparaissent au-dessus du composer pour montrer ce qui est en
   attente. Touchez un chip pour recharger ce message dans la
   boîte et le modifier ; touchez le × d'un chip pour le retirer
   avant son utilisation.
4. Appuyez sur **Esc** (ou sur le bouton stop) pour arrêter la
   réponse à la place.

### Poser une question annexe (side chat)

Un **side chat** est un panneau de question rapide. Il emprunte
cette discussion pour le contexte mais ne la modifie jamais —
fermez-le et rien n'est enregistré.

1. Appuyez sur **Ctrl+;** pour ouvrir ou fermer le side chat.
2. Posez votre question rapide dans le panneau.
3. Fermez-le quand vous avez terminé. Votre conversation
   principale n'est pas touchée.

### Actions sur les messages

Les messages offrent de petites actions (copier, et similaires)
au survol/dans les menus. Utilisez-les pour réutiliser du texte
sans le retaper. Si une réponse part mal, orientez-la (ci-dessus)
ou envoyez simplement un message plus clair — la conversation
conserve tout l'historique dans les deux cas.

### Le sélecteur de modèle et le chip Thinking

Sous la boîte de message, vous trouverez :

- Le **model chip** — touchez-le pour changer le modèle qui répond.
- Le **Thinking chip** — touchez-le pour choisir l'effort de
  réflexion (Off / Default / Max, le libellé dépend du provider).
  Plus de réflexion signifie en général des réponses plus lentes
  et plus soigneuses.
- Une **local engine pill** quand un modèle local est actif.

### Raccourcis clavier que vous utiliserez tous les jours

Tableau complet au chapitre 17. L'essentiel :

| Keys | Ce que ça fait |
|---|---|
| Enter | Envoyer (ou orienter, pendant une réponse) |
| Esc | Arrêter une réponse ; fermer menus/aide |
| F9 | Démarrer ou arrêter une conversation vocale |
| Ctrl+K | Palette de commandes (aller partout en tapant) |
| Ctrl+; | Side chat |
| Ctrl+N | Nouvelle conversation |
| Ctrl+. | Arrêter la réponse en cours |
| `?` | Aide (quand vous ne tapez pas dans une boîte) |

---

## 5. Conversations vocales

**Voice** lance une conversation. Le bouton du microphone à côté du
trombone lance la dictée et laisse le texte dans le champ de saisie pour
que vous puissiez le relire.

### Conversation vocale mains libres (F9)

1. Choisissez un service de discussion. Le fournisseur distant reçoit le texte.
   Pour tout traiter sur ce PC, choisissez un modèle local et activez
   **Total Privacy**.
2. Ouvrez **Settings → Voice & Audio**. Sélectionnez **Jenny** ou utilisez
   **Install Jenny** si nécessaire. La version d’essai portable inclut les
   modèles. Le téléchargement de 301 Mo nécessite une connexion et reste
   bloqué en mode **Total Privacy**. Les voix Windows restent disponibles.
3. Sélectionnez **Voice** ou appuyez sur **F9**. Parlez en anglais, puis
   marquez une pause. Les mots affichés en direct sont provisoires.
   L’agent vocal reçoit la transcription finale. Si vous désactivez cet
   agent, la transcription passe directement au service de discussion.
4. Le micro s’arrête pendant la préparation et la lecture de la réponse.
   Attendez que **Listening** réapparaisse pour reprendre la parole.
5. Dites **stop listening** pendant l’écoute, cliquez sur **End** ou
   appuyez de nouveau sur **F9**. Pendant la lecture, utilisez **F9**.
   Quitter Chat, changer de conversation ou de service arrête l’écoute.

Jenny utilise Sherpa-ONNX sur ce PC. Zipformer affiche les mots et
repère les pauses. Le modèle local sélectionné peut corriger les mots
en direct. Il vérifie ensuite la transcription finale, en découpant les
longs enregistrements en plusieurs segments si nécessaire. L’audio
reste en mémoire. Le texte envoyé est conservé dans la conversation.
Des silences répétés mettent fin à la session.

### Choisir le modèle et le style de l’agent vocal

Dans **Settings → Local AI**, utilisez **Download from Hugging Face** pour
un modèle GGUF public en un seul fichier. **Load voice** et **Load chat**
permettent de choisir un seul modèle local à la fois. Le modèle vocal local
reste compatible avec Chat dans le nuage. **Unload all** garde les modèles
locaux désactivés même après un redémarrage, jusqu’au prochain chargement
manuel. Les tâches locales planifiées attendent que Chat local soit actif.

Dans **Settings → Local AI → Voice agent model**, cliquez sur **Choose local
model**. Sélectionnez **Use for voice** à côté du modèle ou **Browse for
GGUF…** pour choisir un fichier sur ce PC. Attendez que **Ready** apparaisse.
Le modèle reste en mémoire pour les conversations et les résumés vocaux.
Le modèle de discussion habituel exécute les tâches que vous confiez à Gestu.
Si ce modèle est hébergé à distance, les consignes peuvent quitter le PC.
Cliquez sur **Use automatic** pour libérer la mémoire du modèle dédié.

Cliquez sur **Edit persona** pour préciser le style des réponses. Par exemple,
« Réponds brièvement et rappelle mon choix avant de transmettre la tâche. »
Cliquez sur **Save persona**. Le changement prend effet dès la prochaine
réponse vocale et laisse intactes les consignes de discussion.

### Relire les dernières réponses sur le bureau

Le bandeau s’agrandit pendant les longues réponses. Utilisez la molette
pour lire la suite ou cliquez sur **−** pour masquer le texte plus tôt.
Après la lecture, l’échange le plus ancien s’efface en premier. Survolez
le bandeau pour relire les deux derniers échanges. Maintenez **Ctrl** en
utilisant la molette pour régler l’opacité. Pour masquer le texte même au
survol, activez **Settings → Voice & Audio → Desktop ticker & control glow
→ Status only**.

Cliquez sur le bandeau pour le garder ouvert. **History** affiche jusqu’à
120 messages récents de la discussion et de la session vocale en cours.
Utilisez la molette ou les flèches pour parcourir les messages. **Jump to
latest** revient aux derniers échanges. Les échanges vocaux disparaissent
à la fin de la session. Les messages de la discussion restent accessibles.

**Files** regroupe les fichiers créés et signalés dans cette discussion.
Cliquez sur un dossier pour en afficher ou masquer le contenu. Cliquez
sur un fichier pour le sélectionner dans l’Explorateur. Cliquez sur le
titre ou sur **×** pour fermer le panneau.

Pendant une recherche, la discussion et le bandeau indiquent le temps
écoulé et le nombre de fichiers examinés. Pour PowerShell, le compteur
affiche le volume de données reçues. Une commande peut rester silencieuse
pendant son exécution. Gestu conserve jusqu’à 8 Mio de sortie standard
et 1 Mio d’erreurs par commande. L’outil **read_result** permet de
parcourir ces données par pages ou d’y chercher du texte.

### Mot d’activation facultatif sous Windows

Choisissez un modèle de discussion et installez le pack Jenny. Ouvrez **Settings → Voice & Audio → Start with Hey Gestu**. Le micro reste actif pendant la veille et la lecture des réponses. La reconnaissance vocale se fait en anglais, sur le PC. La session se termine quand vous quittez Chat ou fermez Gestu. Elle ne démarre jamais automatiquement.

- Dites **Hey Gestu** seul et attendez **Listening**. Posez votre question, puis marquez une pause pour envoyer le texte au service sélectionné.
- Dites **Stop talking** pour interrompre la lecture et reprendre la parole.
- Dites **Go to sleep** pour revenir en veille. Le micro reste actif. Après plusieurs silences, le mode revient aussi en veille.
- Dites **Stop listening**, appuyez sur **F9** ou cliquez sur **End** pour éteindre le micro.

### Réglages vocaux

**Preview Jenny** joue un extrait. **Read Replies Aloud** lit aussi les
réponses aux messages écrits. **Speech Speed** règle la vitesse des deux
moteurs. Le réglage de hauteur est réservé aux voix Windows. Si le micro
ne fonctionne pas, vérifiez le périphérique d’entrée et les autorisations
du microphone dans Windows.

---
## 6. Projects & jobs

Projects est l'endroit où Gestu travaille sur un dossier — en
toute sécurité. La phrase d'enseignement propre à l'écran le dit
le mieux : « Projects are folders Gestu works in. Pick a folder
to start — Gestu makes a safe copy for each job, so your original
only changes when you choose Keep. »

### Choisir un dossier

1. Ouvrez **Projects** (Ctrl+7).
2. Touchez **Pick a folder** et choisissez le dossier projet sur
   votre PC. Gestu l'enregistre comme **project** : un dossier
   plus tous les travaux démarrés dedans.
3. Les projets avec un dépôt Git (Git est le système de gestion de
   versions que ces dossiers utilisent en général) bénéficient
   ci-dessous du traitement complet de copie sûre.

### Démarrer votre premier travail, étape par étape

1. Le projet étant sélectionné, trouvez le formulaire de nouveau
   travail en bas : la boîte qui dit « What would you like done? ».
2. Décrivez le travail en phrases simples. Soyez précis : nommez
   le fichier, le bogue ou le changement voulu.
3. Choisissez un niveau d'accès (preset) — voir ci-dessous. Le
   formulaire affiche le résumé de ce preset juste en dessous,
   alors lisez-le avant de démarrer.
4. Touchez **Start job**.

Ce qui se passe ensuite :

1. Gestu crée un **worktree** — une copie sûre de votre dossier
   sur sa propre **branch** (une ligne nommée de versions
   enregistrées). La copie vit dans votre dossier projet, dans un
   sous-dossier `.gestu-worktrees`.
2. Le travail tourne dans cette copie.
3. Quand il se termine, le travail vous attend sous **Needs
   review**. Rien n'a touché votre dossier d'origine.

### Les trois presets (niveaux d'accès)

Un **preset** est le niveau d'accès sous lequel tourne un travail.
Les résumés exacts que Gestu vous montre sont :

- **Safe** — « Look and suggest only — never changes your files. »
  Le travail peut lire et suggérer, mais ne peut ni modifier des
  fichiers, ni lancer des commandes, ni utiliser internet.
- **Standard** — « Edits only in the folder you picked, and asks
  before running commands, using the internet, or spending
  more. » C'est le choix du quotidien.
- **Full access** — « Can do anything — only pick this if you
  understand the risks. » Commandes, internet et modifications
  hors du dossier choisi se font sans demander.

Le chapitre 8 les met côte à côte dans un tableau, y compris ce
qui se passe pour les travaux planifiés (sans surveillance).

### Statuts des travaux, en mots simples

| Status | Signification |
|---|---|
| Queued | En attente de démarrage |
| Running | Travaille en ce moment dans sa copie sûre |
| Awaiting review | Terminé ; vous attend sous Needs review |
| Changes requested | Vous avez demandé des changements ; un travail de suivi tourne |
| Done | Conservé (enregistré dans votre dossier sur une branch) |
| Failed | Arrêté à cause d'une erreur ou d'un dépassement de délai |
| Cancelled | Arrêté par vous, ou rejeté avec Undo |

### Arrêter un travail en cours

1. Ouvrez le travail en cours dans Projects.
2. Touchez **Stop job**. Il s'arrête promptement — il n'y a aucune
   question d'autorisation pour arrêter, comme pour arrêter une
   réponse de discussion.

### Masquer les travaux terminés

Le bouton **Finished** au-dessus de la liste des travaux masque
les travaux terminés, de sorte que la liste ne montre que le
travail qui a encore besoin de vous. Quand tout est terminé et
masqué, Gestu affiche « No current jobs. »

---

## 7. Relire le travail

Quand un travail se termine, il vous attend dans Projects sous
**Needs review**. Ouvrez-le pour voir exactement ce que Gestu a
fait avant que quoi que ce soit soit conservé.

### Lire le diff

Un **diff** est la liste des changements, fichier par fichier, en
lignes simples : lignes ajoutées, lignes supprimées, et contexte
autour. Les nouveaux fichiers et les fichiers supprimés sont
signalés ; les fichiers binaires (images, fichiers compilés) sont
étiquetés « Binary file » au lieu d'afficher du charabia.

### Laisser des notes sur des lignes précises

1. Touchez **Add note** sur la ligne dont vous voulez discuter.
2. Tapez ce qui doit changer là (« What should change here? »).
3. Enregistrez la note. Vous pouvez laisser plusieurs notes sur
   des lignes et fichiers différents.

### Demander des changements

1. Laissez une ou plusieurs notes (ci-dessus), puis touchez
   **Ask for changes**.
2. Gestu envoie vos notes à l'assistant comme travail de suivi
   dans la **même copie sûre et la même conversation**, de sorte
   qu'il continue là où il s'était arrêté au lieu de repartir de zéro.
3. L'ancien travail est marqué « Changes requested » dès que le
   suivi démarre ; le suivi revient dans Needs review quand il
   est terminé.

Vous pouvez aussi taper des instructions libres en demandant — les
notes sont livrées comme une simple liste de changements demandés.

### Keep changes (le gros bouton)

**Keep changes** demande d'abord votre confirmation (« Keep
changes in \<folder\>? Gestu will save them to your project. »).
Si vous confirmez :

1. Gestu enregistre tous les changements de la copie du travail
   comme un **commit** — un instantané enregistré dans l'historique
   du contrôle de versions, étiqueté avec le titre du travail —
   sur la branch du travail.
2. Gestu tente ensuite un **fast-forward merge** : si la branch de
   votre dossier d'origine peut simplement avancer pour inclure
   les commits du travail (aucune modification conflictuelle de
   votre côté), il le fait. Votre dossier contient maintenant le travail.
3. Le travail devient **Done** dans les deux cas dès que le commit réussit.

Si la fusion est sautée, Gestu vous le dit en mots simples. Les
raisons possibles sont :

- **« Your original folder has unsaved changes. »** — Vous avez
  modifié des fichiers dans le vrai dossier depuis le démarrage
  du travail. Enregistrez ces modifications ou mettez-les de côté,
  puis fusionnez manuellement la branch du travail avec vos
  outils Git.
- **« Your folder moved on since this job started (or has
  conflicts). »** — La branch du travail et votre dossier ont
  divergé (par exemple vous avez commis autre chose entre-temps),
  de sorte qu'un simple fast-forward est impossible.
- **« Your original folder has no branch checked out. »** — Votre
  dossier n'est actuellement sur aucune branch.

Dans chaque cas de saut, le message vous rassure : « Changes are
saved in the job copy… Your work is safe — open the job branch in
your folder's Git tools to merge it manually. » Rien n'est perdu ;
seule l'étape automatique a été sautée. Il n'existe aucune autre
fusion automatique : Gestu ne fusionne jamais un travail divergé
à votre place.

S'il n'y a aucun changement à conserver, Gestu le dit clairement :
« There are no changes to keep. »

### Undo…

**Undo…** demande d'abord « Discard all changes in the safe copy? ».
Si vous confirmez, Gestu rejette tout changement **non commité**
dans la copie du travail et marque le travail Cancelled. Notez la
limite honnêtement : Undo jette le travail qui n'a pas encore été
committé. Le travail déjà conservé avec Keep vit dans l'historique
de votre dossier — l'annuler est un travail pour vos outils Git,
pas pour ce bouton.

### Push and Create PR

Après un travail conservé, deux boutons de publication apparaissent :

1. **Push** — envoie la branch du travail vers le distant (la
   copie partagée de votre dépôt, en général sur GitHub). Gestu
   demande d'abord confirmation (« Publish changes to GitHub? »)
   et affiche le nom de la branch. Pousser deux fois est sans
   danger : Gestu répond « Already pushed. »
2. **Create PR** — ouvre une **pull request** (une PR : une
   proposition formelle sur GitHub pour fusionner votre branch
   dans le code principal, où l'équipe peut la relire). Conditions :
   - Le travail doit d'abord être **poussé** (« Push first, then
     open a pull request. »).
   - Le distant du dossier doit être sur GitHub, et le **GitHub
     CLI** — un outil de ligne de commande nommé `gh` — doit être
     installé et connecté sur ce PC. Gestu lance `gh` pour vous ;
     s'il est absent ou non connecté, la création de PR échoue
     avec « Pull request creation failed. Please try again. »
     Installez `gh` depuis le site de GitHub, connectez-vous avec
     `gh auth login`, et réessayez.
   - Un travail ne peut avoir qu'une seule PR : « This job already
     has a pull request. »
   - Le bouton est étiqueté **Pushed** une fois la branch en ligne.

Push et PR demandent tous deux votre confirmation d'abord, comme Keep.

---

## 8. Approbations et sécurité

Un **gate** est une question d'autorisation que Gestu pose avant
que quelque chose de plus important se produise. Il existe cinq
gates. Vous rencontrerez surtout le gate d'action ; les autres
apparaissent quand c'est pertinent.

### Les cinq gates, en mots simples

| Gate | Libellé simple | Ce que ça demande |
|---|---|---|
| Action | Permission needed | « May I do this? » — lancer une commande, modifier un fichier, utiliser internet, dépenser plus, conserver des changements, pousser, et actions similaires |
| Root | Elevated permission | « May I do this with administrator-level access? » (seulement quand l'accès élevé est activé dans Settings) |
| Memory | Remember this? | « May I save this as a memory? » — approuver une demande de *remember* l'enregistre ; approuver une demande de *forget* supprime la mémoire stockée. Refuser est toujours le choix sûr |
| Plan | Plan approval | « Here is the plan (numbered steps) — may I follow it? » Approuver autorise ce plan une fois ; cela n'accorde aucune permission permanente |
| Soul | Update persona? | « May I update how I behave (my persona)? » — les instructions permanentes de l'assistant sur lui-même |

### Où l'on répond : Approve Center vs bannières de Chat

- **Dans Chat**, les gates apparaissent comme des bannières dans
  la conversation. Si plus d'une demande attend sur le même gate,
  la bannière affiche un suffixe de profondeur comme « (+2 more
  waiting) » pour que vous sachiez que la file est plus profonde
  que l'élément de tête.
- **Partout ailleurs** (Projects, Harness, Settings, travail
  planifié en arrière-plan), un **Approve Center** global intitulé
  « Needs your answer » liste chaque demande en file avec les
  boutons Approve / Deny. Vous pouvez répondre à n'importe quel
  élément, pas seulement au premier.

Deux règles vous protègent :

- **Esc ne rejette jamais une approbation.** Une demande ne se
  résout que lorsque vous approuvez/refusez (ou sur votre téléphone /
  via la CLI) — ou lorsqu'elle expire.
- **Les délais refusent.** Une demande sans réponse expire après
  2 minutes et vaut « No » (fail-closed). Rien ne se fait parce
  que vous êtes parti.

### Presets comparés (un tableau)

« Sans demander » ci-dessous signifie que le travail peut avancer
en silence. « Demande d'abord » signifie qu'un gate apparaît.

| | Safe | Standard | Full access |
|---|---|---|---|
| Modifier des fichiers | Jamais | Oui, dans le dossier choisi / la copie sûre | Oui, partout |
| Lancer des commandes (shell) | Jamais | Demande d'abord | Oui, sans demander |
| Internet / dépenser plus | Jamais | Demande d'abord | Oui, sans demander |
| Sans surveillance (planifié) | Aucun changement de fichier, jamais | Modifications de fichiers dans le seul dossier choisi ; commandes et internet restent bloqués | Oui |

Le « demande d'abord » de Standard est le cœur de la conception :
le preset du quotidien ne lance jamais en silence une commande,
ne touche jamais le réseau, et ne dépense jamais plus d'argent.

### Le basculeur Full Access Mode (différent du preset)

Settings → **General** contient un interrupteur **Full Access Mode**
séparé (à ne pas confondre avec le preset Full access par travail).
Un preset se choisit par travail ; cet interrupteur est un réglage
global de l'application. Quand il est activé, Gestu vous avertit
en rouge :

> « CAUTION: Full Access Mode is ACTIVE. Destructive file, shell,
> and desktop tools execute without asking. »

— et note que « All destructive confirmation gates are currently
bypassed. » Laissez-le désactivé sauf si vous comprenez pleinement
ce à quoi vous renoncez ; désactivez-le de nouveau quand le travail
risqué est terminé.

### Le sandbox Read-Only (Harness)

Le Harness (chapitre 10) a ses propres trois modes sandbox ;
**Read-Only** est le défaut au premier lancement. En Read-Only,
l'assistant peut regarder mais ne peut pas appliquer de correctifs
de fichiers, les commandes mutantes sont bloquées, et l'aperçu
Files refuse les enregistrements avec « Read-Only sandbox: switch
to Workspace or Full Access to edit files. » Votre choix de sandbox
est mémorisé entre les lancements.

### Travaux imbriqués : profondeur au plus 1

Un travail peut démarrer un travail auxiliaire en son sein
(profondeur 1). Dans cet auxiliaire, démarrer d'autres travaux
est refusé, quel que soit le preset — même Full access. Cela
empêche toute chaîne de travaux incontrôlable de jamais se former :
l'aide peut aider une fois, et pas plus profondément.

---

## 9. Planification et webhooks

La planification lance des travaux selon un horaire sans personne
pour regarder. C'est pourquoi les règles des presets se resserrent
sans surveillance (chapitre 8).

### Créer un travail planifié

1. Ouvrez **Projects**, sélectionnez le projet.
2. Faites défiler jusqu'à la section **Scheduled** (sous la liste
   des travaux).
3. Dans le formulaire, écrivez ce qui doit se passer (« What
   should happen? »).
4. Choisissez quand il tourne (les choix **Runs**) :
   - **Every day** — une fois par jour.
   - **Weekdays** — du lundi au vendredi.
   - **Weekly** — choisissez un jour de semaine (chips Mon–Sun).
5. Réglez l'heure au format 24 heures, comme `09:00`. Gestu rejette
   les autres formats avec « Use 24-hour time like 09:30. »
6. Choisissez un chip de preset (Safe / Standard / Full access — les
   mêmes résumés qu'au chapitre 6). Souvenez-vous de la colonne
   sans surveillance du tableau du chapitre 8 : Safe ne modifie
   jamais de fichiers ; Standard peut modifier des fichiers dans
   le dossier mais ne lance jamais de commandes ni n'utilise
   internet en silence ; Full access peut tout faire.
7. Touchez **Schedule**.

### Modifier ou supprimer un travail planifié

- Chaque ligne planifiée a un bouton **Edit** et un contrôle de
  suppression.
- **Edit** recharge la ligne dans le formulaire ; modifiez ce que
  vous voulez et touchez **Save changes**. **Cancel edit** quitte
  sans enregistrer.
- **Delete** est immédiat — il n'y a ni confirmation ni annulation.
  Perdre un horaire ne coûte que l'horaire lui-même.

### Webhooks : déclencher un travail depuis vos scripts

Un **webhook** est un petit « coup à la porte » sur le réseau qui
démarre un travail quand votre script le lui envoie. Gestu écoute
seulement sur ce PC (loopback — l'adresse `127.0.0.1`, que seuls
les programmes sur cette machine peuvent atteindre).

Configuration :

1. Gestu en cours d'exécution, cherchez dans le dossier de données
   (`%LOCALAPPDATA%\Gestu Data`) le fichier **`webhook.port`**. Il
   contient deux lignes : `PORT=<number>` et `TOKEN=<secret>`. Le
   jeton est secret — traitez ce fichier comme un mot de passe.
2. Votre script envoie un POST HTTP à
   `http://127.0.0.1:<PORT>/trigger/<TOKEN>` avec un corps JSON :

   ```json
   {
     "project_id": "the-project-id",
     "prompt": "Fix the failing login test",
     "title": "Optional friendly title",
     "preset": "standard"
   }
   ```

   `project_id` et `prompt` sont requis. `preset` accepte `safe`,
   `standard` ou `full_access` (mêmes règles sans surveillance que
   les travaux planifiés). Mauvais jeton, mauvais chemin ou mauvaise
   méthode reçoivent tous la même réponse plate « not found » —
   l'écouteur ne révèle pas quelle partie était fausse.

3. Un déclenchement réussi répond `202` avec l'identifiant du
   nouveau travail (`{"task_id": "…"}`). Un déclenchement rejeté
   répond `400` avec une erreur en langage clair que vous pouvez
   montrer telle quelle à l'utilisateur.

### Le registre d'exécution

Chaque exécution planifiée et webhook est écrite dans un **ledger** —
un registre de ce qui a tourné, quand, et comment cela s'est
terminé. Les exécutions webhook sont enregistrées comme des
exécutions manuelles (elles ont été déclenchées manuellement, pas
selon un horaire), y compris les échecs. Vous pouvez relire ces
registres dans la zone Ledger, de sorte que le travail sans
surveillance n'est jamais invisible.

---

## 10. Le Harness (la vue atelier)

Le **Harness** est l'atelier de Gestu : un panneau d'agent, un
panneau PowerShell, et un aperçu de fichiers, pour ceux qui
aiment voir — et tripoter — la machinerie pendant que le travail
se fait. Ouvrez-le avec Ctrl+4. Rien ici ne remplace Projects ;
c'est le même assistant, vu de plus près.

### Les trois onglets

- **Agent** — discuter avec l'assistant au sujet de l'espace de
  travail, y compris les commandes slash (ci-dessous) et le mode plan.
- **PowerShell** — lancer des commandes PowerShell (le shell de
  script de Windows) dans le dossier de l'espace de travail. Les
  commandes tournent dans une session PowerShell persistante liée
  au dossier. C'est un lanceur de commandes, pas un terminal
  interactif complet : les programmes qui exigent des invites
  interactives (connexions interactives, éditeurs de texte) ne
  sont pas utilisables — lancez des commandes qui prennent leur
  entrée dès le départ.
- **Files** (File Preview) — regarder des fichiers, et les
  modifier quand le sandbox le permet (ci-dessous).

### Vue partagée et le séparateur glissable

1. Touchez **Split** dans l'onglet Agent pour afficher Agent et
   Files côte à côte.
2. Glissez le séparateur entre eux : glisser vers la droite
   élargit le panneau Agent ; glisser vers la gauche élargit
   l'aperçu. La largeur de l'aperçu est maintenue entre 220 et
   640 pixels.
3. Touchez de nouveau **Split: ON** pour désactiver la vue partagée.

### Mode Follow

Touchez **Follow** (il affiche « Follow: ON » quand il est actif)
et l'aperçu de fichier saute à chaque fichier que l'assistant
touche, à mesure qu'il le touche. Regarder le mode follow est le
moyen le plus rapide de comprendre ce que fait un long travail.

### Mode plan et approbations de plan

1. Basculez le mode plan avec `/plan` (ou `/plan on` / `/plan off`).
2. Quand il est activé, vos invites sont préfixées de sorte que
   l'assistant esquisse les étapes avant de modifier quoi que ce soit.
3. L'assistant peut soumettre formellement son plan avec son outil
   `submit_plan`. Cela lève un **plan gate** (chapitre 8, « Plan
   approval ») affichant les étapes numérotées. Approuvez pour le
   laisser avancer une fois, ou Deny pour annuler le plan.

### Aperçu modifiable et contrôle d'enregistrement

1. Ouvrez un fichier dans l'onglet Files et tapez pour le modifier.
   Le bouton Save n'est activé que lorsque vous avez des
   modifications non enregistrées.
2. L'enregistrement est contrôlé — trois vérifications ont lieu,
   dans l'ordre :
   - **Vérification sandbox.** En mode Read-Only, l'enregistrement
     est refusé : « Read-Only sandbox: switch to Workspace or Full
     Access to edit files. »
   - **Vérification de taille.** Les fichiers de plus de 256 KB ne
     peuvent pas être enregistrés ici : « File is too large to
     save here. »
   - **Vérification d'autorisation.** Gestu demande « Save changes
     to this file? » — refusez et rien ne change.
3. Les chemins sont aussi vérifiés pour rester dans le dossier de
   l'espace de travail, avant et après l'invite d'autorisation, de
   sorte qu'un enregistrement ne puisse jamais être redirigé hors
   de votre espace de travail.

### Modes sandbox et persistance

Le menu déroulant du sandbox (affiché « Sandbox: … » dans le
Harness) propose :

- **Read-Only** — regardez, ne touchez pas. Les correctifs et les
  commandes mutantes sont bloqués, les enregistrements d'aperçu
  refusés. C'est le défaut au premier lancement.
- **Workspace** (Workspace Write) — modifications et commandes
  permises dans l'espace de travail, toujours contrôlées comme
  d'habitude.
- **Full Access** — pas de mur sandbox ; les gates normaux et vos
  presets s'appliquent toujours.

Votre choix est enregistré et restauré au prochain lancement.

### Commandes slash (tapées dans l'onglet Agent)

| Command | Ce que ça fait |
|---|---|
| `/goal <objective>` | Définir l'objectif de l'espace de travail (tapez `/goal` seul pour le voir) |
| `/plan [on\|off]` | Basculer le mode plan |
| `/todos [add <task>]` | Voir ou ajouter des éléments de liste de contrôle |
| `/jobs` | Lister les travaux PowerShell en arrière-plan |
| `/jobs kill <id>` | Arrêter un travail en arrière-plan |
| `/clear` | Effacer la transcription du Harness |
| `/help` | Afficher cette liste dans l'onglet |

Tout ce qui n'est pas une commande slash est envoyé à l'assistant
comme une invite normale.

### Travaux en arrière-plan

De longues commandes PowerShell peuvent tourner comme travaux en
arrière-plan. `/jobs` les liste (en cours, ou leur code de sortie) ;
`/jobs kill <id>` en arrête un. Arrêter un travail que vous ne
pouvez pas identifier est sans danger — Gestu répond « had already
exited » plutôt que de deviner.

---

## 11. Appairer votre téléphone

L'appairage permet à l'application téléphone Gestu de voir les
éléments qui **ont besoin de vous** (approbations en attente et
travaux en attente de relecture) et de répondre aux approbations
loin de votre bureau. Windows crée le code à saisir sur le téléphone.
Le relais permet aussi de gérer les tâches de Project Manager et de
poursuivre sur le téléphone une conversation choisie sur le PC. Chaque
appareil conserve ses propres conversations et souvenirs.

Gardez Gestu ouvert sur le PC et ouvrez l’application du téléphone pour actualiser les demandes. L’appairage seul ne transfère pas vos discussions ni vos souvenirs personnels.

### Synchronisation des discussions et des souvenirs sous Windows 3.0.2

Android 3.0 permet l’appairage. La synchronisation personnelle nécessite une version compatible du téléphone. En attendant, les sélections restent sur le PC.

1. Dans **Settings → Developer & Diagnostics**, utilisez **Pair via relay**. Saisissez le code sur le téléphone. Si le téléphone utilise déjà le relais, conservez cet appairage.
2. Activez **Chat & memory sync** pour cet appareil et choisissez les **Chats** et **Saved memories** à partager, jusqu’à 64 éléments. Le journal quotidien, les pièces jointes, le raisonnement et les résultats des outils restent privés.
3. Le téléphone demande les changements et charge les messages à la demande. Windows applique les modifications compatibles. En cas de conflit, comparez les versions et choisissez **Keep PC version**, **Use phone version** ou **Accept deletion**.
4. Désactivez le partage pour effacer la sélection et les conflits en attente. Les copies déjà reçues sur le téléphone peuvent subsister. **Total Privacy** suspend cette fonction.


### Option A — On my network (appairage LAN)

Un **LAN** est votre réseau domestique/de bureau — les
ordinateurs et le téléphone sur le même Wi-Fi/routeur. Cette voie
utilise du HTTP simple sur ce réseau de confiance. Sur un réseau
non fiable, utilisez plutôt Tailscale ou un VPN (un tunnel privé
sur internet).

1. Sur le bureau : **Settings → Developer & Diagnostics →
   Pair phone**.
2. Gestu affiche une **IP address + port** et un **6-digit code**.
   Le code est valable **3 minutes** et autorise **5 attempts** —
   les codes faux consomment une tentative, et la fenêtre se ferme
   à zéro. Pendant que la fenêtre est ouverte, les détails sont
   aussi écrits dans `mobile.port` dans le dossier de données ;
   traitez ce fichier comme secret.
3. L'écouteur (la partie de Gestu qui attend le téléphone) ne
   s'ouvre que lorsque vous appuyez sur **Pair phone**. Si la
   fenêtre expire sans usage, elle **se ferme elle-même**. Après
   un appairage réussi, il reste ouvert pour servir votre téléphone.
4. Sur le téléphone : ouvrez l'application Gestu → **Pair with
   computer** → **On my network**, entrez l'adresse et le code, et
   soumettez (le téléphone envoie le code plus le nom de son appareil).
5. Le bureau répond avec un **token** — un code secret, montré une
   seule fois. Le téléphone le stocke dans le stockage sécurisé du
   téléphone. Le bureau ne stocke que son empreinte (hash), jamais
   le token lui-même.
6. Les tokens expirent **90 days** après l'appairage. Après cela,
   appairez de nouveau. (Les appareils appairés par de très
   anciennes versions peuvent ne pas avoir d'expiration enregistrée ;
   les nouveaux appairages obtiennent toujours les 90 jours.)

### Option B — Relay pairing (téléphone partout)

Le **relay** est un serveur intermédiaire (`api.gestu.ca`) qui
transmet des enveloppes scellées entre le téléphone et le bureau
quand ils ne sont pas sur le même réseau. « Scellées » signifie
chiffrées de bout en bout : le relay ne voit jamais vos codes, vos
secrets ni le contenu des messages — il ne stocke que des
empreintes et ne peut pas lire ce qui passe. Il peut cependant
voir des métadonnées comme le fait que des boîtes aux lettres
existent et leurs tailles/délais ; soyez honnête avec vous-même
sur cette limite.

1. Sur le bureau : **Settings → Developer → Pair phone**, choisissez
   l'option relay. Gestu affiche un **6-digit code**. Seule une
   empreinte du code quitte votre PC ; le registre du code expire
   après **5 minutes**.
2. Sur le téléphone : **Pair with computer** → option relay. Entrez
   le code. Le téléphone récupère la clé publique du bureau, scelle
   son secret à cette clé, et remet l'enveloppe scellée au relay.
3. Le bureau vérifie l'appairage terminé toutes les quelques
   secondes, ouvre l'enveloppe, et stocke l'appairage.
4. Laissez Gestu ouvert sur le PC. Sous Windows, la version 3.0.3
   vérifie le relais toutes les deux secondes pendant les échanges.
   En cas d’inactivité du téléphone, l’intervalle passe à 15 secondes,
   puis à cinq minutes et enfin à 30 minutes. Une nouvelle demande
   d’approbation sur le PC relance les vérifications. Le mode
   **Total Privacy** les suspend.

Une requête du téléphone ou une tâche de bot peut attendre jusqu’à
30 minutes. Le délai d’attente du téléphone peut expirer entre-temps.
Sur le PC, ouvrez **Settings → Developer & Diagnostics → Pair phone**
et choisissez **Check now** pour relancer les vérifications. Pour
obtenir des réponses rapides à distance, activez **Keep relay responsive**
pour ce téléphone avant de partir. Cette option consomme plus de données.

### Répondre aux approbations depuis le téléphone

1. Ouvrez l'application téléphone — le compteur « needs you »
   affiche les approbations en attente plus les travaux en attente
   de relecture.
2. Ouvrez un élément et touchez **Approve** ou **Deny**.
3. La réponse repart (LAN directement, ou scellée via le relay) et
   résout le même gate sur le bureau — les mêmes entrées de ledger
   sont écrites comme si vous aviez touché dans l'application. Il
   n'existe aucune voie de confiance séparée et plus faible pour
   le téléphone.

### Annuler l'appairage et révoquer

- **Sur le téléphone :** retirez l'ordinateur de l'écran
  d'appairage de l'application téléphone. Le téléphone oublie son token.
- **Sur le bureau :** Settings → Developer & Diagnostics → liste
  des appareils appairés → **Revoke**. Pour les appareils LAN, le
  token meurt immédiatement. Pour les appareils relay, Gestu
  révoque aussi **côté serveur** : il dit au relay de supprimer le
  registre de l'appareil, de sorte que le téléphone ne peut pas se
  reconnecter même s'il détient encore son secret. Symétriquement,
  si le relay signale que l'appareil a été révoqué côté serveur, le
  bureau oublie localement l'appairage et arrête d'interroger.
- Si le téléphone reçoit une erreur « 401 » (unauthorized), son token
  est parti ou a expiré : appairez de nouveau.

### Notes de sécurité, franchement

- L'appairage LAN est du HTTP simple : quiconque sur ce réseau qui
  pourrait observer le trafic pourrait apprendre des choses.
  Utilisez-le sur des réseaux de confiance, ou enveloppez-le dans
  Tailscale/VPN.
- La voie relay est scellée de bout en bout — l'opérateur du relay
  ne peut pas lire les codes, les secrets ni les approbations —
  mais les métadonnées (existence, taille, délai) lui sont visibles.
- Votre bureau n'écoute sur le réseau qu'après que vous ayez
  appuyé sur **Pair phone**, et l'écouteur se ferme lui-même si la
  fenêtre d'appairage expire sans usage.
- Ne partagez jamais `mobile.port`, `webhook.port` ou `debug.port`
  tant qu'ils sont actifs. Ce sont les clés de votre application
  en cours d'exécution.

### Le Project Manager depuis votre téléphone

Ouvrez **Activity** dans l'application du téléphone, puis l'onglet
**Project Manager**. C'est le chef de projet de votre bureau,
piloté depuis votre poche (voie relay uniquement — un appairage
LAN affiche un court message à la place) :

- **Sélecteur de conversation (barre supérieure).** Un menu
  déroulant en haut de la fenêtre choisit la conversation de bureau
  que le chat lit et écrit. Par défaut, c'est le fil dédié
  **Project Manager** ; choisissez un autre chat de bureau et vos
  messages continuent *ce* fil au lieu d'en commencer un nouveau.
  Chaque message porte sa date et son heure.
- **Démarrer et suivre les tâches.** Décrivez une tâche, choisissez
  le projet, touchez **Start job**. Les tâches tournent sur le
  modèle local de l'appareil lorsqu'un modèle est chargé. Chaque
  carte indique son statut, sa date et son heure, et les derniers
  mots de la tâche — son résumé, ou l'obstacle auquel elle s'est
  arrêtée (par exemple « aucun outil d'écriture sous le preset
  Safe »).
- **Surmonter les obstacles.** Lorsqu'une tâche s'arrête, utilisez
  **Retry with write access** pour la relancer sous le preset
  Standard, **Edit prompt** pour recharger ses mots dans le
  compositeur, **Cancel job** pendant qu'elle tourne, et
  **Keep changes** / **Discard changes** lorsqu'elle attend une
  relecture.
- **Décisions terminées.** Les tâches conservées, annulées ou
  abandonnées quittent la liste des tâches et apparaissent sous
  **Finished decisions** dans la fenêtre Activity du téléphone. Le
  bouton **Clear** dans l'en-tête des tâches (et Clear all
  d'Activity) les retire des deux endroits.
- **Turbo mode.** Le commutateur On/Off active ensemble le Full
  Access du bureau et le preset Full — le même état que le
  commutateur des Settings et la puce **Turbo** à côté du tok/s
  dans la barre de composition du bureau. Les approbations sont
  alors automatiques, mais les snapshots, le chat et les statuts
  des tâches continuent d'arriver sur le téléphone.
- **Journal d'audit.** Tout ce que le téléphone fait — approbations,
  démarrages et relances de tâches, Keep/Discard/Cancel, bascules
  Turbo — est enregistré comme une note `[Phone] …` dans la
  conversation Phone Project Manager du bureau, pour que les deux
  côtés racontent la même histoire.
- **Fichiers.** Cliquez avec le bouton droit sur n'importe quel
  fichier répertorié ou créé (lignes du diff de relecture, fichiers
  du harness, cartes de fichiers du chat) pour le révéler dans
  l'Explorateur Windows.

Si le téléphone affiche un jour « too many messages », le quota
horaire du relay est épuisé — l'application se met en pause
automatiquement ; touchez **Refresh** pour réessayer aussitôt.

---

## 12. La ligne de commande (`gestu-cli`)

`gestu-cli` permet à un script — ou à un autre agent IA de
confiance — d'utiliser un Gestu Desktop **en cours d'exécution** :
lister projets et travaux, démarrer des travaux, vérifier qui a
besoin d'une réponse, répondre aux approbations, et changer
d'écran. Il utilise le même pont que l'application expose en
interne ; il n'existe aucune seconde voie de contrôle cachée.

### Prérequis

1. Gestu Desktop doit être **en cours d'exécution**, démarré avec
   le flag `--debug-server` (il écoute seulement sur ce PC, loopback).
2. La CLI lit un bearer token depuis `<data folder>/debug.port`
   (les lignes `PORT=` / `TOKEN=`). Ce dossier est
   `%LOCALAPPDATA%\Gestu Data` sauf si `GESTU_HOME` pointe ailleurs.
   **N'imprimez, ne commitez et ne partagez jamais le token** — il
   authentifie un contrôle total de l'application en cours d'exécution.

### Commandes

| Command | Ce que ça fait |
|---|---|
| `gestu-cli status` | Gestu tourne-t-il, et faits de base |
| `gestu-cli projects` | Lister les projets |
| `gestu-cli tasks <project_id>` | Lister les travaux d'un projet |
| `gestu-cli needs-you` | Qui vous attend (lecture seule) |
| `gestu-cli dispatch <project_id> <prompt…> [--title T] [--preset safe\|standard\|full_access]` | Démarrer un travail |
| `gestu-cli approve <gate> <id> yes\|no` | Répondre à une invite d'autorisation |
| `gestu-cli goto <route>` | Changer l'écran de l'application |

Ajoutez `--json` n'importe où pour la sortie brute lisible par
machine au lieu des tableaux lisibles.

Exemples :

```text
gestu-cli needs-you --json
gestu-cli dispatch abc123 Fix the failing login test --preset standard
gestu-cli approve action 42 yes
```

### Règles de sécurité (obligatoires)

- Un dispatch tourne sous un **preset** : `safe` (regarder/suggérer
  seulement), `standard` (modifications seulement dans la copie
  sûre du projet, demande avant commandes/internet/dépense
  supplémentaire), `full_access` (seulement quand l'utilisateur
  comprend les risques). N'élevez jamais le preset d'un travail
  au-dessus de ce que l'utilisateur a demandé.
- `approve` répond à une vraie invite d'autorisation dans
  l'application. Approuvez seulement lorsque l'utilisateur l'a
  explicitement instruit pour cette demande précise. En cas de
  doute, lancez `needs-you`, résumez, et demandez.
- Les gates sont `action`, `root`, `memory`, `plan`, `soul`.
  Refuser une demande memory est toujours sûr (rejeter) ;
  approuver une demande forget supprime la mémoire stockée —
  traitez-la avec soin.
- `needs-you` est en lecture seule et sûr à interroger.

Les erreurs reviennent sous forme de messages en langage clair
adaptés à être relayés mot pour mot à l'utilisateur.

---

## 13. Tour d'horizon des Settings

Settings (Ctrl+,) est organisé comme une colonne de neuf sections
à gauche. Vous pouvez replier la colonne avec son chevron, et
rechercher dans Settings depuis la boîte en haut de la colonne.
Chaque section ci-dessous liste ce qu'elle contient et les
contrôles les plus importants.

### General — « Folders, privacy, startup & backup »

Dossiers partagés dans lesquels Gestu peut travailler, les choix
d'affichage de confidentialité, l'interrupteur global **Full
Access Mode** avec son avertissement rouge CAUTION (chapitre 8),
le comportement au démarrage de Windows, et l'**export/import de
sauvegarde** :

- **Encrypted backup (.gss1)** — export/import protégé par une
  phrase de passe que vous tapez. Des phrases de passe notées ou
  perdues signifient des sauvegardes irrécupérables : Gestu ne
  peut pas la réinitialiser pour vous. Choisissez les sections à
  inclure, puis exportez.
- **Plaintext JSON backup** — pratique, mais **non chiffré** : il
  contient les API keys brutes si Services est sélectionné. Gestu
  vous avertit à l'écran ; préférez `.gss1` pour tout ce qui
  contient des clés.
- L'import demande d'abord la phrase de passe pour les fichiers `.gss1`.

### Theme & Canvas — « Realms, scale, custom hex »

Apparence : 17 realms de couleurs (thèmes), échelle d'interface,
et couleurs personnalisées par code hex (un code hex est une
valeur de couleur `#RRGGBB`). Purement cosmétique ; rien de
fonctionnel ne se cache ici.

### Services & Local AI — « Providers, GGUF, Basalt & SafeTensors »

Le chapitre 3 couvre ceci en entier : cartes de providers avec
ordre d'activation/fallback, **Add provider**, API keys, Base URL
personnalisé, **Fetch Models**, dossiers Local Models,
**Local Engines**, et la carte **Gestu Pro** (connexion /
activation de licence — voir chapitre 15 si l'activation échoue).

### Agent, Soul & Memory — « Persona, memory & heartbeat »

La persona de l'assistant (**Soul** — ses instructions permanentes
sur sa conduite), les **memories** stockées (ce dont il se souvient
de vous, soumis au gate memory du chapitre 8), le comportement de
heartbeat (vérifications périodiques), et les tâches
planifiées/internes. Relisez les memories ici avant de leur faire
confiance ; les demandes forget passent par le gate memory.

Dans **Persistent Memory & Daily Log**, cliquez sur **Delete** à côté du souvenir ou de l’entrée du journal, puis sur **Confirm delete**. **Cancel** annule l’opération. Seule l’entrée choisie est supprimée sur ce PC. Les autres entrées du jour et la conversation d’origine restent intactes. Cette fonction est disponible avec Free et Pro.

### Voice & Audio — Conversation vocale, Jenny et dictée

Le chapitre 5 couvre ceci : basculeur **Read Replies Aloud**,
menu déroulant de voix, curseurs **Speech Speed** et
**Speech Pitch**, Test Speak / Stop, et le test de dictation
(microphone).

### Tools & Permissions — « Admin elevation, gates & switches »

Machinerie de sécurité : si les outils peuvent demander une
élévation administrateur (le gate root), le comportement des
gates comme la confirmation des actions destructives, et les
interrupteurs d'autorisation. Le tableau du chapitre 8 est le
modèle mental ; cette page est l'endroit où vit la plomberie. Si
une approbation semble bloquer le travail pour toujours, vérifiez
ici si le gate ou la confirmation pertinent est activé.

### Integrations — « Email IMAP/SMTP & MCP servers »

Connexions externes :

- **Email accounts** (IMAP/SMTP sont les protocoles de messagerie
  standard) — ajoutez des comptes que Gestu peut lire/envoyer.
- **MCP servers** — **MCP** (Model Context Protocol) est un moyen
  standard pour des outils externes d'offrir des capacités à
  l'assistant. Ajoutez des serveurs via HTTP ou comme programmes
  locaux (stdio), ou **Import from Claude Desktop** pour importer
  une configuration existante (les doublons sont sautés).

### Skills — « Installed SKILL.md workflows »

Un **skill** est un flux de travail enregistré et réutilisable dans
un fichier `SKILL.md` (instructions markdown). Les skills installés
apparaissent ici ; vous pouvez en installer d'autres depuis un
fichier. Les skills ne sont que des fichiers que vous contrôlez —
il n'y a aucun marketplace de plugins dans Gestu.

### Developer & Diagnostics — « Telemetry, updates, logs & setup »

- **App updates** — bouton de vérification manuelle, basculeur de
  vérification automatique, contrôles de téléchargement/installation
  (chapitre 14). Le basculeur correspond au choix de l'étape
  Privacy de l'assistant de configuration et vaut désactivé par
  défaut. En **Total Privacy Mode**, les vérifications de mises à
  jour sont entièrement bloquées (« Update check blocked by Total
  Privacy Mode »).
- **Phone pairing** — Pair phone et la liste des appareils appairés
  avec Revoke (chapitre 11).
- **Diagnostics** — affichez et exportez les journaux quand quelque
  chose tourne mal ; les vues d'usage/télémétrie vivent ici aussi.

---

## 14. Mettre à jour Gestu

Depuis la version 3.2.1, Gestu consulte le canal Windows de
`dl.gestu.ca` sur Cloudflare R2. Les versions jusqu’à 3.2.0 consultent
GitHub. Installez une fois un MSI plus récent pour changer de canal.
Les mises à jour se font uniquement vers une version plus récente.

### Vérifier maintenant

1. Settings → **Developer & Diagnostics** → carte App Updates.
2. Touchez le bouton de vérification (« Checking gestu.ca… »
   pendant qu'elle tourne).
3. Les résultats se lisent clairement, par exemple **« Update
   available: v⟨version⟩ »**, ou à jour. Un badge de version
   affiché ailleurs dans l'application signifie simplement qu'une
   version plus récente a été trouvée par une vérification — le
   badge est une information, pas une mise à jour installée.

### Vérifications automatiques (opt-in)

- Le basculeur **Check for updates automatically** est **désactivé
  par défaut**. Vous avez peut-être opté pendant la configuration
  au premier lancement (étape Privacy) ou ici.
- Activé, Gestu vérifie discrètement environ une fois par jour et
  affiche un badge quand une nouvelle version existe. Il ne
  télécharge ni n'installe jamais sans votre clic.
- Avec **Total Privacy Mode** activé, les vérifications sont
  bloquées — zéro trafic sortant l'emporte sur les vérifications
  de mises à jour.

### Télécharger et installer

1. Quand une mise à jour est disponible, touchez **Download update**.
   La progression est affichée (« Downloading… 42% »).
2. Le téléchargement est **vérifié** avant usage : Gestu n'accepte
   que des adresses de téléchargement en `https://` (trafic web
   chiffré) et compare l'empreinte SHA-256 du fichier (une somme
   de contrôle) à celle publiée avec la release. Si la release ne
   fournit aucune empreinte, ou si l'empreinte ne correspond pas,
   Gestu refuse : « Couldn't verify this download. Please try
   again later. » Un fichier non concordant est supprimé, jamais installé.
3. Après un téléchargement vérifié, touchez **Install update**
   pour lancer l'installation. Windows peut afficher ses invites
   normales d'installation (et un avertissement SmartScreen pour
   les versions non signées — voir le chapitre 2).

### Si une vérification échoue

Les problèmes réseau, une release manquante, ou le mode
confidentialité produisent tous des échecs clairs au lieu d'un
comportement silencieux bizarre — voir le tableau de dépannage
au chapitre 15.

---

## 15. Dépannage

Trouvez votre symptôme. Chaque ligne donne la cause probable et
le correctif.

| Symptôme | Cause | Correctif |
|---|---|---|
| Chat ou les travaux ne font rien / erreurs du type « no model » | Aucun modèle configuré ou activé | Settings → Services & Local AI : activez un provider, collez son API key, Fetch Models, choisissez un modèle dans Chat — ou ajoutez un dossier Local Models (chapitre 3) |
| « That project is no longer available. » / projet introuvable | Le dossier a été déplacé ou supprimé après la création du projet | Rechoisissez le dossier dans Projects ; les travaux planifiés/webhook liés à l'ancien chemin échouent fermés avec ce message par conception |
| Keep dit que les changements ont été enregistrés mais non fusionnés : « unsaved changes » | Vous avez des modifications non commitées dans le dossier d'origine | Enregistrez ou mettez de côté ces modifications, puis fusionnez la branch du travail avec vos outils Git (chapitre 7) |
| Keep dit non fusionné : « folder moved on… (or has conflicts) » | Votre branch a avancé depuis le démarrage du travail, donc un fast-forward est impossible | Fusionnez manuellement la branch du travail dans vos outils Git ; votre travail est en sécurité dans la copie du travail |
| Keep dit non fusionné : « no branch checked out » | Le dossier d'origine est en état detached-HEAD (aucune branch) | Faites un checkout d'une branch dans votre dossier, puis fusionnez la branch du travail |
| « There are no changes to keep. » | Le travail a fini par ne rien changer | Normal. Lisez la relecture ; si le travail a raté le but, utilisez Ask for changes ou Undo… |
| Code d'appairage relay expiré / le téléphone ne peut pas terminer l'appairage | Les codes relay vivent 5 minutes ; les codes LAN 3 minutes, 5 essais | Redémarrez l'appairage et entrez le code frais promptement ; en LAN, ne brûlez pas les tentatives en devinant |
| Le téléphone affiche 401 / unauthorized | Token expiré (90 days), révoqué, ou mauvais appareil | Réappairez l'appareil (chapitre 11) ; sur le bureau, Revoke puis appairez frais |
| Le téléphone ne voit jamais les approbations | Application fermée, vérification du relais en attente ou mode **Total Privacy** activé | Ouvrez Gestu sur les deux appareils. Si vous utilisez le relais, vérifiez le mode de confidentialité du PC. Lorsque les vérifications sont actives, choisissez **Check now** sous **Pair phone**. |
| La voix s'arrête : « microphone stopped after repeated silence » | Le micro s'est arrêté 3 fois de suite sans parole ; Gestu réessaie à 300ms/600ms/1200ms, puis s'arrête proprement | Vérifiez que le bon microphone est sélectionné dans les réglages son de Windows, parlez promptement après avoir appuyé sur F9, et testez la dictation dans Settings → Voice & Audio |
| La dictation ne capture rien | Mauvais micro/micro par défaut, ou autorisation micro Windows désactivée | Test de dictation dans Settings → Voice & Audio ; autorisez l'accès au microphone dans Windows Settings → Privacy |
| « File is too large to save here. » (aperçu Harness) | Les enregistrements d'aperçu sont plafonnés à 256 KB | Modifiez le fichier dans votre éditeur habituel ; l'aperçu sert aux correctifs rapides |
| Enregistrement refusé : « Read-Only sandbox… » | Le sandbox du Harness est Read-Only (le défaut) | Basculez le sandbox du Harness sur Workspace ou Full Access (chapitre 10), puis enregistrez |
| Échec de vérification de mise à jour / « Download failed » | Aucun réseau, dl.gestu.ca injoignable, ou Total Privacy Mode le bloque | Vérifiez votre connexion ; désactivez Total Privacy Mode pour une vérification manuelle ; réessayez plus tard (chapitre 14) |
| « Couldn't verify this download. » | La release n'a donné aucune somme de contrôle, ou le téléchargement n'y correspond pas | Gestu a refusé exprès. Réessayez plus tard ; n'installez pas ce fichier à la main depuis ailleurs |
| Create PR échoue | `gh` (GitHub CLI) manquant/non connecté, ou travail pas encore poussé | Poussez d'abord (chapitre 7), installez `gh`, lancez `gh auth login`, réessayez |
| Les approbations s'empilent sans réponse | Chaque demande expire après 2 minutes en « No » | Répondez dans les bannières de Chat ou l'Approve Center ; le suffixe de profondeur (« +N more waiting ») montre la profondeur de file — traitez la file promptement |
| Échec de connexion / activation de licence pour Gestu Pro | L'activation a besoin du réseau et d'une licence valide ; Total Privacy Mode la bloque | Désactivez Total Privacy Mode, vérifiez votre connexion, et activez depuis la **Pro card** dans Settings → Services & Local AI. L'usage local/BYOK gratuit n'exige aucune activation |

Toujours bloqué ? Developer & Diagnostics vous permet d'exporter
des journaux de diagnostic — joignez-les en signalant un problème.

---

## 16. Glossaire — les mots que Gestu utilise

Les onze premières entrées correspondent au libellé de l'aide
dans l'application (`?`). Les autres sont des ajouts en une ligne
dans le même esprit.

- **Worktree** — Une copie sûre de votre dossier projet créée pour
  un seul travail. Votre dossier d'origine n'est pas touché tant
  que vous ne choisissez pas Keep.
- **Job** — Un morceau de travail dans un projet, comme corriger
  un bogue. Chaque travail tourne dans sa propre copie sûre.
- **Review changes** — Voir exactement ce qu'un travail a changé,
  fichier par fichier, en lignes simples. Rien n'est conservé
  tant que vous ne touchez pas Keep.
- **Branch** — Une ligne nommée de versions enregistrées de votre
  projet. Chaque travail obtient sa propre branch de sorte que
  les travaux parallèles ne se percutent pas.
- **Model** — Le cerveau IA qui fait le travail. Gestu choisit
  par défaut un bon polyvalent ; vous pouvez le changer dans Settings.
- **Tokens and cost** — Les tokens sont la façon dont l'IA compte
  le texte — plus de texte coûte plus cher. Gestu estime le coût
  par travail et le mode Standard demande avant de dépenser plus.
- **Access levels** — Safe : regarder et suggérer seulement.
  Standard : modifications seulement dans votre dossier et demande
  d'abord. Full access : peut tout faire — choisissez seulement si
  vous comprenez les risques.
- **Permission** — Quand un travail doit faire quelque chose de
  plus important — lancer une commande ou atteindre internet —
  Gestu demande ici d'abord. Les demandes sans réponse expirent en No.
- **Side chat** — Un panneau de question rapide. Il emprunte cette
  discussion pour le contexte mais ne la modifie jamais —
  fermez-le et rien n'est enregistré.
- **Project** — Un dossier dans lequel Gestu peut travailler, plus
  tous les travaux démarrés dedans.
- **Voice conversation** — Appuyez sur F9 (ou sur le bouton voix)
  et parlez simplement : Gestu écoute, répond à voix haute, puis
  écoute de nouveau. Appuyez de nouveau sur F9 pour arrêter.
- **Dispatch** — Envoyer un travail tourner dans sa copie sûre.
  « Dispatch a job » signifie simplement le démarrer.
- **Preset** — Le niveau d'accès sous lequel tourne un travail :
  Safe, Standard ou Full access (voir Access levels). Les presets
  se choisissent par travail ; les travaux planifiés en lient un
  à la création.
- **Gate** — Une des cinq questions d'autorisation (action, root,
  memory, plan, soul). Les gates s'empilent ; les gates sans
  réponse expirent en No après 2 minutes.
- **Diff** — La liste fichier par fichier de ce qui a changé :
  lignes ajoutées, lignes supprimées, et contexte. L'écran de
  relecture est un diff.
- **Safe copy / worktree copy** — La même chose qu'un worktree :
  la copie jetable qu'un travail modifie, promue dans votre
  dossier seulement quand vous faites Keep.
- **Commit** — Un instantané enregistré dans l'historique de votre
  projet : « ces fichiers étaient comme ceci à cet instant. »
  Keep en crée un étiqueté avec le titre du travail.
- **Fast-forward merge** — Avancer directement la branch de votre
  dossier pour inclure les commits d'un travail, possible seulement
  quand votre côté n'a pas divergé. Il ne réécrit jamais l'historique.
- **Pull request (PR)** — Une proposition sur GitHub pour fusionner
  une branch dans le code principal, pour relecture avant qu'elle
  n'atterrisse.
- **Provider** — Un service qui vend l'accès aux modèles (OpenAI,
  Anthropic, Gestu Pro, etc.). Vous activez les providers et collez
  leurs API keys dans Settings.
- **API key** — Votre code secret d'un provider. Quiconque le
  détient peut dépenser le crédit de votre compte.
- **Token (pairing)** — Le secret qu'un téléphone appairé présente
  pour prouver que c'est votre téléphone. Le bureau ne stocke que
  son empreinte ; les tokens expirent après 90 days.
- **Relay** — Le serveur intermédiaire qui transmet des enveloppes
  scellées (chiffrées) entre votre téléphone et le bureau quand ils
  sont sur des réseaux différents. Il ne peut pas lire le contenu.
- **Webhook** — Un petit « coup » HTTP qu'un script envoie pour
  déclencher un travail, adressé à `127.0.0.1` avec un token secret
  dans le chemin (`webhook.port` contient les détails).
- **Sandbox** — Un mode cloisonné limitant ce que l'assistant peut
  changer. Le sandbox du Harness va de Read-Only (regarder
  seulement) à Full Access.
- **Steering** — Réorienter une réponse pendant qu'elle arrive en
  continu : tapez et appuyez sur Enter ; votre message se met en
  file comme chip et pousse la réponse. Esc l'arrête à la place.
- **Ledger** — Le registre des exécutions planifiées et webhook :
  ce qui a tourné, quand, et comment cela s'est terminé.
- **Soul** — La persona de l'assistant : des instructions permanentes
  sur sa conduite. Les changements passent par le gate soul.
- **Skill** — Un flux de travail enregistré dans un fichier
  `SKILL.md` que l'assistant peut suivre sur demande. Aucun
  marketplace impliqué.

---

## 17. Raccourcis clavier et commandes — référence rapide

Chaque combinaison ci-dessous est câblée dans l'application aujourd'hui.

### Navigation & windows

| Keys | Fait |
|---|---|
| Ctrl+1 | Chat |
| Ctrl+2 | Today |
| Ctrl+3 | Studio |
| Ctrl+4 | Harness |
| Ctrl+5 | Ledger |
| Ctrl+7 | Projects |
| Ctrl+, | Settings |
| Ctrl+Shift+T | Today drawer (dans Chat) ; depuis Today, retour à Chat |
| Ctrl+B | Basculer la barre latérale (depuis Settings/Harness : retour à Chat avec barre latérale affichée) |
| Ctrl+N | Nouvelle conversation |
| Ctrl+K | Palette de commandes — tapez pour sauter à un écran ou une action ; ↑/↓ déplacent, Enter ouvre, Esc ferme |

Ctrl+6 est volontairement non lié (Settings possède Ctrl+,).

### Chat & voice

| Keys | Fait |
|---|---|
| Enter | Envoyer un message ; pendant une réponse, oriente la réponse |
| Esc | Arrêter une réponse ; fermer la palette, puis Help, puis les menus. Ne rejette jamais une approbation |
| F9 | Démarrer/arrêter la conversation vocale mains libres (F9 seul uniquement) |
| Ctrl+Shift+V | Bascule aussi la conversation vocale |
| Ctrl+. | Arrêter la réponse en cours |
| Ctrl+; | Basculer le side chat |
| Ctrl+V | Coller une image/un fichier copié pour le joindre |
| `?` | Ouvrir Help — seulement quand vous ne tapez pas dans une boîte de texte (sinon `?` tape normalement) |

### Commandes slash du Harness

`/goal`, `/plan [on|off]`, `/todos [add <task>]`, `/jobs`,
`/jobs kill <id>`, `/clear`, `/help` — voir le chapitre 10.

### Ligne de commande

`gestu-cli status | projects | tasks | needs-you | dispatch |
approve | goto` — voir le chapitre 12 pour la syntaxe et les
règles de sécurité.

---

## Ce que Gestu ne fait délibérément pas

Pour que vous puissiez faire confiance aux limites :

- Aucune fusion automatique au-delà du fast-forward merge au Keep —
  le travail divergé est à vous de le fusionner avec des outils Git.
- Aucune notification push du téléphone, et aucun démarrage de
  travaux depuis l'application téléphone dans cette version.
- Aucun marketplace de plugins, aucune exécution cloud de vos
  travaux — le travail tourne sur ce PC.
- Aucun contournement global « never ask me anything » caché dans
  un coin : l'interrupteur Full Access Mode dans Settings → General
  est explicite, avertit en rouge quand il est actif, et vous
  pouvez le désactiver de nouveau.
- Le panneau de navigateur dans l'application garde les
  téléchargements désactivés et partage un seul profil de
  navigateur entre les projets (les profils par projet ne sont
  pas proposés).

Si une future version ajoute l'un de ces éléments, ce manuel le
dira dans le chapitre qui le couvre — d'ici là, considérez leur
absence comme une promesse, pas comme un oubli.





