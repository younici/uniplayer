import Downloads from "./components/Downloads";
import Faq from "./components/Faq";
import Features from "./components/Features";
import FinalCta from "./components/FinalCta";
import Footer from "./components/Footer";
import Hero from "./components/Hero";
import HowItWorks from "./components/HowItWorks";
import Nav from "./components/Nav";
import NotFound from "./components/NotFound";
import Privacy from "./components/Privacy";
import Tagline from "./components/Tagline";
import { SiteProvider, useSite } from "./state";

function Page() {
  const { t } = useSite();
  const path = window.location.pathname;
  if (path !== "/" && path !== "/index.html") {
    return <NotFound />;
  }

  return (
    <>
      <a
        href="#main"
        className="sr-only focus:not-sr-only focus:fixed focus:top-4 focus:left-4 focus:z-50 focus:rounded-xl focus:bg-white focus:px-3 focus:py-2 focus:button-sm focus:text-black"
      >
        {t.skip}
      </a>
      <Nav />
      <main id="main">
        <Hero />
        <Features />
        <Tagline />
        <HowItWorks />
        <Downloads />
        <Privacy />
        <Faq />
        <FinalCta />
      </main>
      <Footer />
    </>
  );
}

/** Single-page UniPlayer landing with OS-aware latest release downloads and branded 404 fallback. */
export default function App() {
  return (
    <SiteProvider>
      <Page />
    </SiteProvider>
  );
}
