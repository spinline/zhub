# Security

Keep the HTTP interface and MQTT broker on a trusted network. Use a VPN for remote access. A password is optional. Set one in Settings to restrict the API. Browser sessions expire after 30 days or a service restart. Logout ends the current session. Password changes invalidate existing sessions.

Protect backup archives, state files, MQTT credentials, pairing codes and network keys. Never attach them to an issue.

For a suspected vulnerability, use [private reporting](https://github.com/spinline/zhub/security/advisories/new) if enabled. Otherwise request a private contact channel from the maintainer without posting sensitive details. Include the affected release and impact. Security fixes target the latest beta.
