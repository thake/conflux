#!/bin/sh
set -e
# BigBlueButton's HTML5 bundle hardcodes window.location.hostname (omitting the port)
# in BBBWebApi.buildURL and LiveKit fallback URLs, which breaks non-443 local setups.
# Patch them to use window.location.host so https://localhost:8443 and :9443 work natively.
for f in /usr/share/bigbluebutton/html5-client/bundle.*.js; do
    [ -f "$f" ] || continue
    sed -i \
        -e 's/r=window\.location,o=r\.hostname,i=r\.protocol/r=window.location,o=r.host,i=r.protocol/g' \
        -e 's/hostname = _window\$location\.hostname/hostname = _window$location.host/g' \
        -e 's/window\.location\.hostname,"\/livekit"/window.location.host,"\/livekit"/g' \
        -e 's/window\.location\.hostname, "\/livekit"/window.location.host, "\/livekit"/g' \
        "$f"
done

# Preserve the non-443 port in the Host header forwarded to bbb-graphql-middleware
# so its WebSocket Origin ("localhost:8443") matches Host ("localhost:8443").
if [ -f /etc/nginx/bbb/graphql.nginx ]; then
    sed -i 's/proxy_set_header[[:space:]]\+Host[[:space:]]\+\$host;/proxy_set_header Host \$http_host;/g' /etc/nginx/bbb/graphql.nginx
fi
