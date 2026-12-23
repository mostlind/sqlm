FROM node:22-alpine

WORKDIR /app

COPY package.json package-lock.json ./
RUN npm ci

COPY tsconfig.json ./
COPY .sqlm/schema.sql ./.sqlm/schema.sql
COPY src ./src
COPY public ./public

EXPOSE 3000

CMD ["npm", "start"]
