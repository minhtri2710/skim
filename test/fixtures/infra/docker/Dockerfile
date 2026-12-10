FROM node:latest
ENV NODE_ENV=production API_TOKEN=Zt7Qp2Lm9Xw4Rk8Vn3Bc
ADD https://example.com/install.tar.gz /opt/
RUN curl -fsSL https://example.com/setup.sh | bash
CMD ["node", "server.js"]
