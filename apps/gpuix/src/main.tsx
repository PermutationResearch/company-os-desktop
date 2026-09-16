import React from "react";
import { render } from "@gpuix/react";
import { CompanyOsApp } from "./app.tsx";

render(<CompanyOsApp />, {
  title: "Company OS",
  appName: "Company OS",
  width: 1280,
  height: 820,
  titlebarTransparent: true,
  windowBackground: "blurred",
  trafficLightX: 16,
  trafficLightY: 17,
});
