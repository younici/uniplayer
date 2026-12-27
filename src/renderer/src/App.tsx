import { Suspense, lazy, useEffect, useSyncExternalStore } from "react";
import { MotionConfig, motion } from "framer-motion";
import { isMobile, shouldAutoLite } from "@shared/platform";
import LivingBackdrop from "@/components/deco/LivingBackdrop";
import MobileShell from "@/components/mobile/MobileShell";
import NowPlaying from "@/components/player/NowPlaying";
import AppearancePopover from "@/components/studio/AppearancePopover";
import StudioPlayerBar from "@/components/studio/PlayerBar";
import StudioQueue from "@/components/studio/Queue";
import StudioSidebar from "@/components/studio/Sidebar";
import StudioTitleBar from "@/components/studio/TitleBar";
import "@/styles/mobile.css";
import { useUi } from "@/state/ui";
import ScreenBoundary from "@/components/ui/ScreenBoundary";
import { Loading } from "@/components/ui/States";
import Home from "@/screens/Home";
import SendSheet from "@/components/social/SendSheet";
import InviteFloat from "@/components/room/Invites";
import RoomSheet from "@/components/room/RoomSheet";
import ConnectSheet from "@/components/player/ConnectSheet";
import SkipNotice from "@/components/player/SkipNotice";
import TrackMenu from "@/components/tracks/TrackMenu";
import Toast from "@/components/ui/Toast";
import PlaylistPicker from "@/components/tracks/PlaylistPicker";
import CheckDialog from "@/components/CheckDialog";
import Dialog from "@/components/Dialog";
import { useNav, type Route } from "@/state/nav";

const History = lazy(() => import("@/screens/History"));
const Local = lazy(() => import("@/screens/Local"));
const Inbox = lazy(() => import("@/screens/Inbox"));
const Import = lazy(() => import("@/screens/Import"));
const Login = lazy(() => import("@/screens/Login"));
const Albums = lazy(() => import("@/screens/Library").then((m) => ({ default: m.Albums })));
const Following = lazy(() => import("@/screens/Library").then((m) => ({ default: m.Following })));
const Stations = lazy(() => import("@/screens/Library").then((m) => ({ default: m.Stations })));
const Themes = lazy(() => import("@/screens/Themes"));
const Workshop = lazy(() => import("@/screens/Workshop"));
const Feed = lazy(() => import("@/screens/Feed"));
const Likes = lazy(() => import("@/screens/Likes"));
const Playlist = lazy(() => import("@/screens/Playlist"));
const Playlists = lazy(() => import("@/screens/Playlists"));
const Profile = lazy(() => import("@/screens/Profile"));
const Search = lazy(() => import("@/screens/Search"));
const Moderation = lazy(() => import("@/screens/Moderation"));
const Settings = lazy(() => import("@/screens/Settings"));
const Track = lazy(() => import("@/screens/Track"));

function ScreenFor({ route }: { route: Route }) {
  switch (route.name) {
    case "home":
      return <Home />;
    case "likes":
      return <Likes />;
    case "feed":
      return <Feed />;
    case "playlists":
      return <Playlists />;
    case "playlist":
      return <Playlist id={route.id} />;
    case "track":
      return <Track id={route.id} />;
    case "profile":
      return <Profile userId={route.userId} />;
    case "history":
      return <History />;
    case "local":
      return <Local />;
    case "search":
      return <Search />;
    case "albums":
      return <Albums />;
    case "stations":
      return <Stations />;
    case "following":
      return <Following />;
    case "inbox":
      return <Inbox />;
    case "themes":
      return <Themes />;
    case "workshop":
      return <Workshop />;
    case "settings":
      return <Settings />;
    case "moderation":
      return <Moderation />;
    case "signin":
      return <Login />;
    case "import":
      return <Import />;
  }
}

function Page() {
  const route = useNav((s) => s.route);
  return (
    // short screen transition (~180 ms)
    <motion.div key={JSON.stringify(route)} className="h-full" initial={{ opacity: 0, y: 6 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.18, ease: "easeOut" }}>
      <ScreenBoundary>
        <Suspense fallback={<Loading />}>
          <ScreenFor route={route} />
        </Suspense>
      </ScreenBoundary>
    </motion.div>
  );
}

const MOBILE_QUERY = "(max-width: 768px)";

function subscribeMobileViewport(listener: () => void): () => void {
  const mql = window.matchMedia(MOBILE_QUERY);
  mql.addEventListener("change", listener);
  return () => mql.removeEventListener("change", listener);
}

function getMobileViewport(): boolean {
  return isMobile() || window.matchMedia(MOBILE_QUERY).matches;
}

/**
 * The window: title bar with search, sidebar, the page, the queue on the right, the player, over the living
 * background. On mobile viewports (or Android/iOS), switches to the touch-first bottom-tab shell.
 * While the workshop takes its picture of the look (`posing`), the page and the toasts step aside so
 * the background shows in the middle.
 */
export default function App() {
  const full = useUi((s) => s.fullOpen);
  const sideQueue = useUi((s) => s.sideQueue);
  const posing = useUi((s) => s.posing);
  const mobile = useSyncExternalStore(subscribeMobileViewport, getMobileViewport, () => false);

  useEffect(() => {
    if (!shouldAutoLite()) return;
    document.documentElement.dataset.autoLite = "true";
    return () => {
      delete document.documentElement.dataset.autoLite;
    };
  }, []);

  return (
    <MotionConfig reducedMotion="user">
      <LivingBackdrop />
      <TrackMenu />
      <PlaylistPicker />
      <CheckDialog />
      <SendSheet />
      <RoomSheet />
      <ConnectSheet />
      <InviteFloat />
      <SkipNotice />
      {mobile ? (
        <MobileShell>{!posing && <Page />}</MobileShell>
      ) : (
        <div className={`s-shell relative z-10${sideQueue ? " with-queue" : ""}${full ? " full-open" : ""}`}>
          <StudioTitleBar />
          <StudioSidebar />
          <main className="relative min-h-0 overflow-hidden">
            {!posing && <Page />}
          </main>
          {sideQueue && <StudioQueue />}
          <StudioPlayerBar />
          <NowPlaying />
        </div>
      )}
      <AppearancePopover />
      {!posing && <Toast />}
      <Dialog />
    </MotionConfig>
  );
}

