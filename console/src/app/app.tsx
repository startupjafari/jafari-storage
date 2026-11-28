import { useState } from 'react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, type RouterHistory } from '@tanstack/react-router'
import { ApiError } from 'shared/api/client'
import { currentToken, subscribe } from 'shared/api/auth'
import { ConfirmProvider, OverflowHint, Toaster, TooltipProvider } from 'shared/ui'
// For its side effect: remembers what was pressed, so windows grow out of that element
// (shared/lib/modal-origin.ts). Must be listening before the first click.
import 'shared/lib/modal-origin'
import { createAppRouter } from './router'

export function createQueryClient(): QueryClient {
  return new QueryClient({
    defaultOptions: {
      queries: {
        staleTime: 5_000,
        // Client errors (4xx) and "not configured" (501) do not get better
        // by retrying; network and server errors get two more tries.
        retry: (failures, error) => {
          if (error instanceof ApiError && error.status >= 400 && error.status < 500) return false
          if (error instanceof ApiError && error.status === 501) return false
          return failures < 2
        },
        refetchOnWindowFocus: true,
      },
      mutations: { retry: false },
    },
  })
}

export function App({
  queryClient,
  history,
}: {
  queryClient?: QueryClient
  history?: RouterHistory
}) {
  const [client] = useState(() => {
    const c = queryClient ?? createQueryClient()
    // Nothing cached under one identity may be shown to the next: the cache goes the moment
    // the token does — synchronously, before the sign-in screen starts its own queries.
    subscribe(() => {
      if (!currentToken()) c.clear()
    })
    return c
  })
  const [router] = useState(() => createAppRouter(history))
  return (
    <QueryClientProvider client={client}>
      <TooltipProvider delayDuration={200}>
        <ConfirmProvider>
          <RouterProvider router={router} />
          {/* Toasts follow the chosen theme (shared/lib/theme). */}
          <Toaster />
          {/* The full text, with Copy, of any text cut off with an ellipsis. */}
          <OverflowHint />
        </ConfirmProvider>
      </TooltipProvider>
    </QueryClientProvider>
  )
}
