import React from 'react'
import { Navigate, Route, Routes, useLocation, useParams } from 'react-router-dom'
import { useAuth } from './auth'
import Layout from './components/Layout'
import Landing from './pages/Landing'
import { CheckEmail, Forgot, Login, Signup } from './pages/Auth'
import Dashboard from './pages/Dashboard'
import Plans from './pages/Plans'
import PlanNew from './pages/PlanNew'
import PlanDetail from './pages/PlanDetail'
import Runs from './pages/Runs'
import RunView from './pages/RunView'
import Outreach from './pages/Outreach'
import Chat from './pages/Chat'
import EmailFinder from './pages/EmailFinder'
import Crm, { ContactPage } from './pages/Crm'
import ExtensionAuthorize from './pages/ExtensionAuthorize'
import Usage from './pages/Usage'
import ApiAccess from './pages/ApiAccess'
import ApiReference from './pages/ApiReference'
import Settings from './pages/Settings'
import Join from './pages/Join'
import { Privacy, Terms } from './pages/Legal'
import { Pricing, Product, UseCases } from './pages/Site'
import { RouteMeta } from './components/Site'
import { AppSkeleton } from './components/Skeleton'
import SupportChat from './components/SupportChat'

function RequireAuth({ children }: { children: React.ReactElement }) {
  const { me, loading } = useAuth()
  const loc = useLocation()
  // The app's own frame with a skeleton in it, not a blank "Loading…" page
  // that the purple chrome then snaps in over.
  if (loading) return <AppSkeleton />
  // The query rides along: the extension's sign-in page is all query.
  if (!me) return <Navigate to="/login" state={{ from: loc.pathname + loc.search }} replace />
  // Signed in, but the address is not proven yet: nothing else will answer.
  if (!me.email_verified) return <Navigate to="/verify" replace />
  return children
}

/// Old run links keep working: /app/runs/12 → /app/executions/12.
function RunRedirect() {
  const { id } = useParams()
  return <Navigate to={`/app/executions/${id}`} replace />
}

export default function App() {
  const { me, loading } = useAuth()
  return (
    <>
    <RouteMeta />
    <Routes>
      {/* Always the landing page, signed in or not.
          It used to redirect a signed-in visitor to /app, which broke the back
          button for them permanently: Back from /app lands here, and here sent
          them straight forward again. The browser's Back looked dead, and the
          marketing site was unreachable to anyone with an account.
          Landing shows "Open Huntwell" instead of the sign-in buttons when it
          knows who you are, so the redirect bought nothing anyway. */}
      <Route path="/" element={<Landing />} />
      <Route path="/login" element={<Login />} />
      <Route path="/signup" element={<Signup />} />
      <Route path="/verify" element={<CheckEmail />} />
      <Route path="/forgot" element={<Forgot />} />
      {/* An invite link: readable signed out, acceptable only as the invitee. */}
      <Route path="/join/:token" element={<Join />} />
      {/* The public site: what Huntwell is, before anyone signs in. */}
      <Route path="/product" element={<Product />} />
      <Route path="/use-cases" element={<UseCases />} />
      <Route path="/pricing" element={<Pricing />} />
      <Route path="/terms" element={<Terms />} />
      <Route path="/privacy" element={<Privacy />} />
      {/* Huntwell for Chrome's sign-in: its own page, not inside the app's frame,
          because it opens in Chrome's small sign-in window. */}
      <Route
        path="/app/extension/authorize"
        element={
          <RequireAuth>
            <ExtensionAuthorize />
          </RequireAuth>
        }
      />
      <Route
        path="/app"
        element={
          <RequireAuth>
            <Layout />
          </RequireAuth>
        }
      >
        <Route index element={<Dashboard />} />
        <Route path="plans" element={<Plans />} />
        <Route path="plans/new" element={<PlanNew />} />
        <Route path="plans/:id" element={<PlanDetail />} />
        <Route path="executions" element={<Runs />} />
        <Route path="executions/:id" element={<RunView />} />
        {/* Anything already pointing at the old word still lands. */}
        <Route path="runs" element={<Navigate to="/app/executions" replace />} />
        <Route path="runs/:id" element={<RunRedirect />} />
        {/* The cross-plan Results page is gone; a plan's own Results tab is
            where results live. Old links still land. */}
        <Route path="prospects" element={<Navigate to="/app/plans" replace />} />
        <Route path="chat" element={<Chat />} />
        <Route path="chat/:id" element={<Chat />} />
        <Route path="email-finder" element={<EmailFinder />} />
        <Route path="outreach" element={<Outreach />} />
        <Route path="crm" element={<Crm />} />
        <Route path="crm/:id" element={<ContactPage />} />
        <Route path="usage" element={<Usage />} />
        <Route path="api-access" element={<ApiAccess />} />
        <Route path="api-docs" element={<ApiReference />} />
        <Route path="settings" element={<Settings />} />
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
    {/* Help from anywhere: the public site, sign-in, and the app. */}
    <SupportChat />
    </>
  )
}
