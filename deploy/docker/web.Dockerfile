FROM node:24-bookworm-slim AS build
WORKDIR /src
COPY package*.json ./
COPY apps/web/package.json apps/web/
COPY apps/desktop/package.json apps/desktop/
COPY contracts/package.json contracts/
RUN npm ci --no-audit --no-fund
COPY apps/web/ apps/web/
COPY apps/desktop/scripts/speech/build-options.cjs apps/desktop/scripts/speech/
COPY contracts/ contracts/
ARG SPEECH_BUILD_MODE=api
ENV SPEECH_BUILD_MODE=${SPEECH_BUILD_MODE}
WORKDIR /src/apps/web
RUN npx vue-tsc -b && npx vite build

FROM nginx:1.27-alpine
COPY --from=build /src/apps/web/dist /usr/share/nginx/html
COPY deploy/docker/nginx/default.conf /etc/nginx/conf.d/default.conf
EXPOSE 80
CMD ["nginx", "-g", "daemon off;"]
