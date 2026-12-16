import { MapPin } from "lucide-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";

/** A setup note for the owner. The public site never shows it. */
export function MapHint() {
  return (
    <Alert>
      <MapPin />
      <AlertTitle>The site shows the week's hours next to the address</AlertTitle>
      <AlertDescription>
        To show a map there, paste a Google Maps embed URL into <code>location.mapEmbedUrl</code> in{" "}
        <code>lib/site.config.ts</code>.
      </AlertDescription>
    </Alert>
  );
}
