import type { SocialLink } from "../ipc";
import { useApi } from "../api/context";
import { PRODUCTS } from "../products";
import { useToast } from "../ui/Toast";
import { operationFailureText } from "./format";

const LINKS: { id: SocialLink; tag: string; title: string }[] = [
  { id: "wheel", tag: "Character wheel", title: "Wheel of Fate" },
  { id: "wiki", tag: "In progress", title: "pd2rX wiki" },
];

/** pd2rX's own pages, side by side under the news and styled like it. Rust owns the URLs. */
export function LinkCards() {
  const api = useApi();
  const toast = useToast();
  return (
    <section className="link-cards" aria-label="pd2rX pages">
      {LINKS.map(({ id, tag, title }) => (
        <button
          key={id}
          type="button"
          className="feed-item"
          onClick={() =>
            void api
              .openSocialLink(id)
              .catch((e) => toast.show({ tone: "error", text: operationFailureText(e, PRODUCTS[0].short) }))
          }
        >
          <span className="feed-meta">
            <span className="feed-tag">{tag}</span>
          </span>
          <span className="feed-title">
            {title} <span aria-hidden="true">↗</span>
            <span className="sr-only"> (opens in your browser)</span>
          </span>
        </button>
      ))}
    </section>
  );
}
