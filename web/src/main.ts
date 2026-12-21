import { createApp } from "vue";
import { createRouter, createWebHashHistory } from "vue-router";
import App from "./App.vue";
import { i18n } from "./i18n";
import "./styles/tokens.css";
import "./styles/base.css";
import FilesView from "./views/FilesView.vue";
import TransfersView from "./views/TransfersView.vue";
import SettingsView from "./views/SettingsView.vue";

const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: "/", redirect: "/files" },
    { path: "/files", component: FilesView },
    { path: "/transfers", component: TransfersView },
    { path: "/transfers/:id", component: TransfersView },
    { path: "/settings", component: SettingsView },
    { path: "/settings/:section", component: SettingsView },
  ],
});

createApp(App).use(i18n).use(router).mount("#app");
