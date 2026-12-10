#!/usr/bin/env bash
# Replaces the two installers attached to the Discord message of the downloads channel (posted by a webhook).
# Its text is left alone: the site writes the download count in it (Website app/DownloadsMessage.php).
#   DISCORD_INSTALLER_WEBHOOK=<webhook address> scripts/update-discord-message.sh <windows exe> <linux binary>
set -euo pipefail
message=1573964663845294130
: "${DISCORD_INSTALLER_WEBHOOK:?}"
answer=$(mktemp)
trap 'rm -f "$answer"' EXIT
# The address goes through a configuration read from stdin: never in the process list nor in an error message.
status=$(printf 'url = "%s/messages/%s"\n' "${DISCORD_INSTALLER_WEBHOOK%/}" "$message" | curl --config - --silent --request PATCH \
    --user-agent 'LiberlNewsInstaller (https://leliberlnews.fr, 1.0)' --retry 3 --max-time 300 \
    --form-string 'payload_json={"attachments":[{"id":0,"filename":"InstallateurLiberlNews.exe"},{"id":1,"filename":"InstallateurLiberlNews-linux"}]}' \
    --form "files[0]=@$1;filename=InstallateurLiberlNews.exe;type=application/octet-stream" \
    --form "files[1]=@$2;filename=InstallateurLiberlNews-linux;type=application/octet-stream" \
    --output "$answer" --write-out '%{http_code}')
if [ "$status" != 200 ]; then
    echo "Discord a répondu $status : $(head -c 300 "$answer")" >&2
    exit 1
fi
# Discord's answer is the message as it now stands.
for file in "$1" "$2"; do
    grep -Eq "\"size\": ?$(wc -c < "$file" | tr -d ' ')[,}]" "$answer" || { echo "Taille inattendue dans le message pour $file" >&2; exit 1; }
done
echo "Message Discord mis à jour."
